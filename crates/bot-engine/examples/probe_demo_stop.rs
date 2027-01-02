//! Probe stop-loss Bybit DEMO (langkah 2A.1): membuktikan bahwa `StopMarket` jual spot lewat
//! jalur REST yang sama dengan `BybitExecutionClient` (mode Demo) benar-benar menjadi order
//! kondisional aktif di bursa.
//!
//! Fail-closed: hanya `mode = "demo"`. Mode live/backtest ditolak apa pun isi LIVE_TRADING_ENABLED.
//! Bawaan `--dry-run` tanpa jaringan dan tanpa kunci API. Kunci dibaca adapter dari lingkungan
//! (BYBIT_DEMO_API_KEY, BYBIT_DEMO_API_SECRET); file `.env` tidak pernah dibaca.
//!
//! Jalankan:
//!   cargo run -p bot-engine --example probe_demo_stop -- --config config/bot.toml            # dry-run
//!   ... -- --verify-only                  # baca saldo + order terbuka (Order dan StopOrder)
//!   ... -- --execute --max-usdt 10        # beli kecil, pasang stop, buktikan stop aktif, bersihkan
//!   ... -- --execute --keep-open          # sama, tetapi stop dibiarkan hidup (uji kriteria b)
//!   ... -- --cleanup                      # batalkan semua order terbuka dan jual sisa BTC

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use bot_core::{
    config::{BotConfig, Mode},
    risk::{Decision, RiskGuard},
};
use bot_engine::{
    data::{self, SIZE_PRECISION},
    spot_stop,
    strategy::{net_fill_qty, round_qty_down, stop_price},
};
use nautilus_bybit::{
    common::{
        enums::{
            BybitAccountType, BybitEnvironment, BybitOrderFilter, BybitOrderStatus,
            BybitProductType,
        },
        urls::bybit_http_base_url,
    },
    http::{client::BybitHttpClient, models::BybitOrder, query::BybitWalletBalanceParams},
};
use nautilus_model::{
    enums::{OrderSide, OrderType},
    identifiers::{AccountId, ClientOrderId, InstrumentId, VenueOrderId},
    instruments::{Instrument, InstrumentAny},
    types::{Price, Quantity},
};
use rust_decimal::prelude::ToPrimitive;

/// `minOrderAmt` spot Bybit untuk BTCUSDT.
const MIN_ORDER_USDT: f64 = 5.0;
const MIN_QTY: f64 = 0.000_001;
/// Saldo base di bawah nilai ini dianggap debu, bukan posisi.
const DUST_USDT: f64 = 1.0;
/// Presisi harga bawaan dry-run offline (`tickSize` BTCUSDT spot Bybit = 0,1).
/// Mode jaringan memakai presisi asli dari `/v5/market/instruments-info`.
const DEFAULT_PRICE_PRECISION: u8 = 1;
/// Batas menunggu stop terlihat aktif di bursa (kriteria c).
const STOP_VISIBLE_SECS: u64 = 10;
/// Harga acuan dry-run offline; hanya untuk menghitung ukuran, bukan harga pasar.
const DEFAULT_REF_PRICE: f64 = 60_000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    DryRun,
    VerifyOnly,
    Execute,
    Cleanup,
}

#[derive(Debug, Clone, PartialEq)]
struct Cli {
    config: String,
    action: Action,
    keep_open: bool,
    reduce_only: bool,
    max_usdt: Option<f64>,
    ref_price: f64,
}

fn positive(flag: &str, v: Option<&String>) -> anyhow::Result<f64> {
    let v: f64 = v
        .with_context(|| format!("{flag} butuh nilai"))?
        .parse()
        .with_context(|| format!("{flag} harus angka"))?;
    if !(v.is_finite() && v > 0.0) {
        bail!("{flag} harus bilangan berhingga > 0");
    }
    Ok(v)
}

fn parse_args(args: &[String]) -> anyhow::Result<Cli> {
    let mut cli = Cli {
        config: "config/bot.toml".into(),
        action: Action::DryRun,
        keep_open: false,
        reduce_only: false,
        max_usdt: None,
        ref_price: DEFAULT_REF_PRICE,
    };
    let mut chosen: Option<Action> = None;
    let mut set_action = |a: Action| -> anyhow::Result<()> {
        if chosen.is_some_and(|c| c != a) {
            bail!("pilih satu saja di antara --dry-run, --verify-only, --execute, --cleanup");
        }
        chosen = Some(a);
        Ok(())
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--config" => cli.config = it.next().context("--config butuh path")?.clone(),
            "--dry-run" => set_action(Action::DryRun)?,
            "--verify-only" => set_action(Action::VerifyOnly)?,
            "--execute" => set_action(Action::Execute)?,
            "--cleanup" => set_action(Action::Cleanup)?,
            "--keep-open" => cli.keep_open = true,
            "--reduce-only" => cli.reduce_only = true,
            "--max-usdt" => cli.max_usdt = Some(positive("--max-usdt", it.next())?),
            "--ref-price" => cli.ref_price = positive("--ref-price", it.next())?,
            other => bail!("argumen tidak dikenal: {other}"),
        }
    }
    cli.action = chosen.unwrap_or(Action::DryRun);
    if cli.keep_open && cli.action != Action::Execute {
        bail!("--keep-open hanya berlaku bersama --execute");
    }
    if cli.max_usdt.is_some() && !matches!(cli.action, Action::DryRun | Action::Execute) {
        bail!("--max-usdt hanya berlaku untuk --dry-run atau --execute");
    }
    Ok(cli)
}

/// Gerbang mode: hanya Demo. `effective_mode` dipanggil dulu agar live tanpa flag tetap
/// ditolak dengan pesan aslinya; live dengan flag pun ditolak di sini.
fn ensure_demo(cfg: &BotConfig, live_flag: Option<&str>) -> anyhow::Result<()> {
    match cfg.effective_mode(live_flag)? {
        Mode::Demo => Ok(()),
        other => bail!(
            "probe ini hanya untuk mode demo; config memakai mode {}",
            other.as_str()
        ),
    }
}

#[derive(Debug, Clone, PartialEq)]
struct ProbePlan {
    entry: f64,
    stop: f64,
    qty: f64,
    /// Perkiraan qty jual setelah potongan fee beli dalam base.
    stop_qty_est: f64,
    risk_guard_qty: f64,
}

fn round_price(price: f64, precision: u8) -> f64 {
    let scale = 10_f64.powi(i32::from(precision));
    (price * scale).round() / scale
}

/// Ukuran probe: RiskGuard menentukan batas atas; `--max-usdt` hanya boleh menurunkan.
fn plan_probe(
    cfg: &BotConfig,
    equity: f64,
    entry: f64,
    price_precision: u8,
    max_usdt: Option<f64>,
) -> anyhow::Result<ProbePlan> {
    let equity = cfg.strategy.bot_capital.map_or(equity, |c| c.min(equity));
    let stop = round_price(
        stop_price(entry, cfg.strategy.stop_loss_pct),
        price_precision,
    );
    let mut guard = RiskGuard::new(cfg.risk, equity);
    let Decision::Allow { qty: risk_qty } = guard.check_entry(equity, entry, stop, 0, 1) else {
        bail!("RiskGuard menolak entry probe");
    };
    let mut want = risk_qty;
    if let Some(cap) = max_usdt {
        want = want.min(cap / entry);
    }
    let qty = round_qty_down(want, SIZE_PRECISION, MIN_QTY)
        .context("ukuran probe di bawah qty minimum")?;
    if qty * entry < MIN_ORDER_USDT {
        bail!(
            "nilai beli {:.2} USDT di bawah minimum Bybit {MIN_ORDER_USDT} USDT",
            qty * entry
        );
    }
    let stop_qty_est = net_fill_qty(qty, qty * cfg.risk.fee_rate, SIZE_PRECISION)
        .context("qty stop di bawah minimum")?;
    if stop_qty_est * stop < MIN_ORDER_USDT {
        bail!(
            "nilai stop {:.2} USDT di bawah minimum Bybit {MIN_ORDER_USDT} USDT; naikkan --max-usdt",
            stop_qty_est * stop
        );
    }
    Ok(ProbePlan {
        entry,
        stop,
        qty,
        stop_qty_est,
        risk_guard_qty: risk_qty,
    })
}

fn print_plan(cfg: &BotConfig, cli: &Cli, plan: &ProbePlan) {
    println!("Simbol            : {}", cfg.symbol);
    println!("Harga acuan       : {:.2}", plan.entry);
    println!("Qty RiskGuard     : {:.6}", plan.risk_guard_qty);
    println!(
        "1. Market Buy     : {:.6} (~{:.2} USDT)",
        plan.qty,
        plan.qty * plan.entry
    );
    println!(
        "2. StopMarket Sell: ~{:.6} @ trigger {:.2} (FallsTo), reduce_only={}",
        plan.stop_qty_est, plan.stop, cli.reduce_only
    );
    println!(
        "3. Poll /v5/order/realtime selama {STOP_VISIBLE_SECS} dtk (orderFilter=Order dan StopOrder)"
    );
    println!("4. Tak terlihat -> Market Sell darurat dan keluar non-zero");
    println!(
        "5. {}",
        if cli.keep_open {
            "--keep-open: stop dibiarkan hidup di Bybit Demo"
        } else {
            "Bersihkan: batalkan stop dan jual BTC"
        }
    );
}

// ---- Bagian jaringan (hanya jalan untuk --verify-only, --execute, --cleanup) ----

struct Ctx {
    client: BybitHttpClient,
    account: AccountId,
    instrument_id: InstrumentId,
    symbol: String,
    base: String,
    price_precision: u8,
}

async fn ctx(cfg: &BotConfig) -> anyhow::Result<Ctx> {
    let pair = data::spot_instrument(&cfg.symbol)?;
    let client = BybitHttpClient::new_with_env(
        None,
        None,
        Some(bybit_http_base_url(BybitEnvironment::Demo).to_string()),
        true,
        false,
        30,
        3,
        500,
        5_000,
        5_000,
        None,
    )?;
    if client.credential().is_none() {
        bail!(
            "kunci API demo tidak ada: set BYBIT_DEMO_API_KEY dan BYBIT_DEMO_API_SECRET di lingkungan"
        );
    }
    let base = pair.base_currency.code.to_string();
    let instrument_id = pair.id();
    // Ambil definisi instrumen asli dari Bybit Demo agar `tickSize` (price_precision) cocok.
    let fetched = client
        .request_instruments(BybitProductType::Spot, Some(cfg.symbol.clone()), None)
        .await
        .context("gagal memuat instrumen spot dari Bybit Demo")?;
    let price_precision = if let Some(inst) = fetched.into_iter().find(|i| i.id() == instrument_id)
    {
        inst.price_precision()
    } else {
        client.cache_instrument(InstrumentAny::CurrencyPair(pair));
        DEFAULT_PRICE_PRECISION
    };
    Ok(Ctx {
        client,
        account: AccountId::from("BYBIT-001"),
        instrument_id,
        symbol: cfg.symbol.clone(),
        base,
        price_precision,
    })
}

fn f64_of(d: rust_decimal::Decimal) -> f64 {
    d.to_f64().unwrap_or(0.0)
}

impl Ctx {
    async fn last_price(&self) -> anyhow::Result<f64> {
        let params = nautilus_bybit::http::query::BybitTickersParamsBuilder::default()
            .category(BybitProductType::Spot)
            .symbol(self.symbol.clone())
            .build()?;
        let t = self.client.request_tickers(&params).await?;
        t.first()
            .context("ticker kosong")?
            .last_price
            .parse()
            .context("last_price bukan angka")
    }

    /// (saldo USDT, saldo base) dari wallet Unified.
    async fn balances(&self) -> anyhow::Result<(f64, f64)> {
        let params = BybitWalletBalanceParams {
            account_type: BybitAccountType::Unified,
            coin: None,
        };
        let resp = self.client.get_wallet_balance(&params).await?;
        let (mut usdt, mut base) = (0.0, 0.0);
        for w in &resp.result.list {
            for c in &w.coin {
                if c.coin.as_str() == "USDT" {
                    usdt = f64_of(c.wallet_balance);
                } else if c.coin.as_str() == self.base {
                    base = f64_of(c.wallet_balance);
                }
            }
        }
        Ok((usdt, base))
    }

    async fn open_orders(&self, f: BybitOrderFilter) -> anyhow::Result<Vec<BybitOrder>> {
        let r = self
            .client
            .get_open_orders(
                BybitProductType::Spot,
                Some(self.symbol.clone()),
                None,
                None,
                None,
                None,
                None,
                Some(f),
                Some(50),
                None,
            )
            .await?;
        Ok(r.result.list)
    }

    async fn all_open_orders(&self) -> anyhow::Result<Vec<(BybitOrderFilter, BybitOrder)>> {
        let mut out = Vec::new();
        for f in [BybitOrderFilter::Order, BybitOrderFilter::StopOrder] {
            out.extend(self.open_orders(f).await?.into_iter().map(|o| (f, o)));
        }
        Ok(out)
    }

    async fn market(&self, side: OrderSide, qty: f64, tag: &str) -> anyhow::Result<ClientOrderId> {
        let id = ClientOrderId::from(format!("PROBE-{tag}-{}", now_ms()).as_str());
        self.client
            .submit_order(
                self.account,
                BybitProductType::Spot,
                self.instrument_id,
                id,
                side,
                OrderType::Market,
                Quantity::new(qty, SIZE_PRECISION),
                None,
                None,
                None,
                None,
                false,
                false,
                false,
                None,
                None,
                None,
                None,
                None,
            )
            .await?;
        Ok(id)
    }

    async fn stop_sell(
        &self,
        qty: f64,
        trigger: f64,
        reduce_only: bool,
    ) -> (ClientOrderId, anyhow::Result<()>) {
        let id = ClientOrderId::from(format!("PROBE-STOP-{}", now_ms()).as_str());
        if reduce_only {
            let res = self
                .client
                .submit_order(
                    self.account,
                    BybitProductType::Spot,
                    self.instrument_id,
                    id,
                    OrderSide::Sell,
                    OrderType::StopMarket,
                    Quantity::new(qty, SIZE_PRECISION),
                    None,
                    None,
                    Some(Price::new(trigger, self.price_precision)),
                    None,
                    true,
                    false,
                    false,
                    None,
                    None,
                    None,
                    None,
                    None,
                )
                .await
                .map(|_| ());
            return (id, res);
        }
        // Gunakan jalur spot_stop (`orderFilter: "StopOrder"`) agar Bybit tidak mengeksekusi
        // order kondisional sebagai market sell biasa (bug nautilus-bybit 0.71.0).
        let res = spot_stop::place_stop_sell(
            &self.client,
            &self.symbol,
            id.as_str(),
            qty,
            trigger,
            self.price_precision,
        )
        .await
        .map(|_| ());
        (id, res)
    }

    /// Batalkan semua order terbuka lalu jual sisa base di atas minimum.
    async fn cleanup(&self) -> anyhow::Result<()> {
        for (f, o) in self.all_open_orders().await? {
            println!("membatalkan {} ({f:?}) {:?}", o.order_id, o.order_status);
            self.client
                .cancel_order(
                    self.account,
                    BybitProductType::Spot,
                    self.instrument_id,
                    None,
                    Some(VenueOrderId::from(o.order_id.as_str())),
                )
                .await?;
        }
        let (usdt, base) = self.balances().await?;
        let price = self.last_price().await?;
        println!("saldo: USDT {usdt:.4}, {} {base:.8}", self.base);
        match round_qty_down(base, SIZE_PRECISION, MIN_QTY) {
            Some(q) if q * price >= MIN_ORDER_USDT => {
                self.market(OrderSide::Sell, q, "CLEAN").await?;
                println!("jual {q:.6} {} dengan Market Sell", self.base);
            }
            _ => println!("sisa {} di bawah minimum order; tidak dijual", self.base),
        }
        Ok(())
    }
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

fn describe(f: BybitOrderFilter, o: &BybitOrder) -> String {
    format!(
        "filter={f:?} id={} link={} {:?} {:?} stopType={:?} qty={} trigger={} reduceOnly={} status={:?}",
        o.order_id,
        o.order_link_id,
        o.side,
        o.order_type,
        o.stop_order_type,
        o.qty,
        o.trigger_price,
        o.reduce_only,
        o.order_status
    )
}

async fn verify_only(cx: &Ctx) -> anyhow::Result<()> {
    let (usdt, base) = cx.balances().await?;
    println!("Saldo USDT: {usdt:.4}, {}: {base:.8}", cx.base);
    for f in [BybitOrderFilter::Order, BybitOrderFilter::StopOrder] {
        let list = cx.open_orders(f).await?;
        println!("Order terbuka orderFilter={f:?}: {}", list.len());
        for o in &list {
            println!("  {}", describe(f, o));
        }
    }
    Ok(())
}

/// Qty base bersih dari fill beli: jumlah fill dikurangi komisi dalam base (aturan strategi).
async fn net_bought_qty(cx: &Ctx, buy: &ClientOrderId) -> anyhow::Result<f64> {
    for _ in 0..5 {
        let fills = cx
            .client
            .request_fill_reports(
                cx.account,
                BybitProductType::Spot,
                Some(cx.instrument_id),
                None,
                None,
                Some(50),
            )
            .await?;
        let mine: Vec<_> = fills
            .iter()
            .filter(|f| f.client_order_id.as_ref() == Some(buy))
            .collect();
        if !mine.is_empty() {
            let qty: f64 = mine.iter().map(|f| f.last_qty.as_f64()).sum();
            let fee: f64 = mine
                .iter()
                .filter(|f| f.commission.currency.code.as_str() == cx.base)
                .map(|f| f.commission.as_f64())
                .sum();
            println!("fill beli: {qty:.8} {}, komisi base {fee:.8}", cx.base);
            return net_fill_qty(qty, fee, SIZE_PRECISION).context("qty bersih di bawah minimum");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let (_, base) = cx.balances().await?;
    println!("peringatan: fill tidak ditemukan; memakai saldo wallet {base:.8}");
    round_qty_down(base, SIZE_PRECISION, MIN_QTY).context("saldo base kosong; beli tidak terisi?")
}

async fn execute(cx: &Ctx, cfg: &BotConfig, cli: &Cli) -> anyhow::Result<()> {
    let price = cx.last_price().await?;
    let (usdt, base) = cx.balances().await?;
    println!(
        "Saldo USDT {usdt:.4}, {} {base:.8}, harga {price:.2}",
        cx.base
    );
    if base * price >= DUST_USDT {
        bail!(
            "sudah memegang {} (~{:.2} USDT); jalankan --cleanup dulu",
            cx.base,
            base * price
        );
    }
    let open = cx.all_open_orders().await?;
    if !open.is_empty() {
        bail!("ada {} order terbuka; jalankan --cleanup dulu", open.len());
    }
    let plan = plan_probe(cfg, usdt, price, cx.price_precision, cli.max_usdt)?;
    print_plan(cfg, cli, &plan);

    let buy = cx
        .market(OrderSide::Buy, plan.qty, "BUY")
        .await
        .context("Market Buy gagal; cek posisi dengan --verify-only / --cleanup")?;
    let net = net_bought_qty(cx, &buy).await?;
    let (_, held) = cx.balances().await?;
    let trigger = round_price(
        stop_price(price, cfg.strategy.stop_loss_pct),
        cx.price_precision,
    );
    println!("qty stop bersih {net:.6} (wallet {held:.8}), trigger {trigger:.2}");

    // Galat submit tidak otomatis berarti stop tidak ada (lookup pasca-submit bisa gagal untuk
    // order kondisional), jadi tetap diperiksa lewat polling menggunakan order_link_id yang sama.
    let (stop_id, stop_res) = cx.stop_sell(net, trigger, cli.reduce_only).await;
    if let Err(e) = &stop_res {
        println!("submit_order StopMarket ({stop_id}) mengembalikan galat: {e:#}");
    }
    let stop_link = stop_id.to_string();

    let mut found: Option<(BybitOrderFilter, BybitOrder)> = None;
    for _ in 0..STOP_VISIBLE_SECS {
        tokio::time::sleep(Duration::from_secs(1)).await;
        found = cx.all_open_orders().await?.into_iter().find(|(_, o)| {
            o.side == nautilus_bybit::common::enums::BybitOrderSide::Sell
                && o.order_link_id.as_str() == stop_link.as_str()
                && matches!(
                    o.order_status,
                    BybitOrderStatus::Untriggered | BybitOrderStatus::New
                )
        });
        if found.is_some() {
            break;
        }
    }

    let Some((f, o)) = found else {
        println!(
            "GAGAL kriteria (c): stop tidak terlihat aktif dalam {STOP_VISIBLE_SECS} dtk; menutup posisi"
        );
        let flat = round_qty_down(held, SIZE_PRECISION, MIN_QTY).unwrap_or(net);
        cx.market(OrderSide::Sell, flat, "EMERG").await?;
        bail!("stop tidak terbukti aktif; posisi ditutup dengan Market Sell {flat:.6}");
    };
    println!("TERBUKTI (a): stop aktif di bursa -> {}", describe(f, &o));
    println!(
        "Catatan: terlihat lewat orderFilter={f:?}; reduce_only dikirim={}, bursa melaporkan={}",
        cli.reduce_only, o.reduce_only
    );
    if cli.keep_open {
        println!(
            "--keep-open: stop dibiarkan hidup. Matikan proses engine lalu cek di Bybit Demo (kriteria b)."
        );
        println!("Bersihkan nanti dengan --cleanup.");
    } else {
        println!("Membersihkan (tanpa --keep-open)...");
        cx.cleanup().await?;
    }
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cli = parse_args(&args)?;
    let cfg = BotConfig::from_file(&cli.config)?;
    ensure_demo(&cfg, std::env::var("LIVE_TRADING_ENABLED").ok().as_deref())?;

    match cli.action {
        Action::DryRun => {
            let equity = cfg
                .strategy
                .bot_capital
                .unwrap_or(cfg.strategy.initial_balance);
            let plan = plan_probe(
                &cfg,
                equity,
                cli.ref_price,
                DEFAULT_PRICE_PRECISION,
                cli.max_usdt,
            )?;
            println!("DRY-RUN (tanpa jaringan, tanpa order). Ekuitas acuan {equity:.2} USDT.");
            print_plan(&cfg, &cli, &plan);
            Ok(())
        }
        Action::VerifyOnly => verify_only(&ctx(&cfg).await?).await,
        Action::Cleanup => ctx(&cfg).await?.cleanup().await,
        Action::Execute => execute(&ctx(&cfg).await?, &cfg, &cli).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../../config/bot.example.toml");

    fn cfg_mode(mode: &str) -> BotConfig {
        let s = EXAMPLE.replace("mode = \"demo\"", &format!("mode = \"{mode}\""));
        BotConfig::from_toml_str(&s).unwrap()
    }

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn live_dan_backtest_ditolak_walau_flag_live_true() {
        for flag in [None, Some("true"), Some("false")] {
            assert!(
                ensure_demo(&cfg_mode("live"), flag).is_err(),
                "live {flag:?}"
            );
            assert!(
                ensure_demo(&cfg_mode("backtest"), flag).is_err(),
                "backtest {flag:?}"
            );
            assert!(
                ensure_demo(&cfg_mode("demo"), flag).is_ok(),
                "demo {flag:?}"
            );
        }
    }

    #[test]
    fn sizing_tidak_pernah_melebihi_riskguard() {
        let cfg = cfg_mode("demo");
        let guard = RiskGuard::new(cfg.risk, 1_000.0);
        let stop = round_price(
            stop_price(100_000.0, cfg.strategy.stop_loss_pct),
            DEFAULT_PRICE_PRECISION,
        );
        let ceiling = guard.position_size(1_000.0, 100_000.0, stop);
        let full = plan_probe(&cfg, 1_000.0, 100_000.0, DEFAULT_PRICE_PRECISION, None).unwrap();
        assert!(full.qty <= ceiling && full.qty > ceiling - 0.000_002);
        // cap yang lebih besar dari RiskGuard tidak menaikkan ukuran
        let big = plan_probe(&cfg, 1_000.0, 100_000.0, DEFAULT_PRICE_PRECISION, Some(1e9)).unwrap();
        assert_eq!(big.qty, full.qty);
        // cap kecil menurunkan
        let small =
            plan_probe(&cfg, 1_000.0, 100_000.0, DEFAULT_PRICE_PRECISION, Some(7.0)).unwrap();
        assert!(small.qty < full.qty && small.qty * 100_000.0 <= 7.0 + 1e-9);
    }

    #[test]
    fn max_usdt_di_bawah_minimum_bursa_ditolak() {
        let cfg = cfg_mode("demo");
        assert!(plan_probe(&cfg, 1_000.0, 100_000.0, DEFAULT_PRICE_PRECISION, Some(4.0)).is_err());
        // beli lolos 5 USDT tetapi nilai stop (harga lebih rendah) di bawah 5 USDT
        assert!(plan_probe(&cfg, 1_000.0, 100_000.0, DEFAULT_PRICE_PRECISION, Some(5.0)).is_err());
    }

    #[test]
    fn bot_capital_membatasi_ekuitas() {
        let mut cfg = cfg_mode("demo");
        let uncapped =
            plan_probe(&cfg, 10_000.0, 100_000.0, DEFAULT_PRICE_PRECISION, None).unwrap();
        cfg.strategy.bot_capital = Some(1_000.0);
        let capped = plan_probe(&cfg, 10_000.0, 100_000.0, DEFAULT_PRICE_PRECISION, None).unwrap();
        assert!(capped.qty < uncapped.qty);
    }

    #[test]
    fn cli_bawaan_dry_run() {
        let cli = parse_args(&[]).unwrap();
        assert_eq!(cli.action, Action::DryRun);
        assert_eq!(cli.config, "config/bot.toml");
        assert!(!cli.keep_open && !cli.reduce_only);
        assert_eq!(
            parse_args(&args(&["--dry-run"])).unwrap().action,
            Action::DryRun
        );
    }

    #[test]
    fn order_hanya_dengan_execute_eksplisit() {
        for a in [
            &["--max-usdt", "10"][..],
            &["--reduce-only"],
            &["--config", "x"],
        ] {
            assert_eq!(
                parse_args(&args(a)).unwrap().action,
                Action::DryRun,
                "{a:?}"
            );
        }
        assert_eq!(
            parse_args(&args(&["--execute"])).unwrap().action,
            Action::Execute
        );
        assert!(parse_args(&args(&["--keep-open"])).is_err());
        assert!(parse_args(&args(&["--verify-only", "--keep-open"])).is_err());
    }

    #[test]
    fn aksi_bertentangan_ditolak() {
        for pair in [
            ["--execute", "--cleanup"],
            ["--verify-only", "--execute"],
            ["--dry-run", "--execute"],
            ["--cleanup", "--verify-only"],
        ] {
            assert!(parse_args(&args(&pair)).is_err(), "{pair:?}");
        }
        assert!(parse_args(&args(&["--execute", "--execute"])).is_ok());
    }

    #[test]
    fn nilai_argumen_tidak_valid_ditolak() {
        for a in [
            &["--max-usdt"][..],
            &["--max-usdt", "0"],
            &["--max-usdt", "-1"],
            &["--max-usdt", "nan"],
            &["--max-usdt", "abc"],
            &["--config"],
            &["--bogus"],
        ] {
            assert!(parse_args(&args(a)).is_err(), "{a:?}");
        }
    }

    #[test]
    fn qty_stop_bersih_setelah_komisi_base_sama_dengan_aturan_engine() {
        assert_eq!(
            net_fill_qty(0.001, 0.000_001, SIZE_PRECISION),
            Some(0.000_999)
        );
        assert_eq!(net_fill_qty(0.001, 0.0, SIZE_PRECISION), Some(0.001));
        assert_eq!(net_fill_qty(0.000_001, 0.000_001, SIZE_PRECISION), None);
        let cfg = cfg_mode("demo");
        let p = plan_probe(
            &cfg,
            1_000.0,
            100_000.0,
            DEFAULT_PRICE_PRECISION,
            Some(10.0),
        )
        .unwrap();
        assert_eq!(
            Some(p.stop_qty_est),
            net_fill_qty(p.qty, p.qty * cfg.risk.fee_rate, SIZE_PRECISION)
        );
        assert!(p.stop_qty_est < p.qty);
        // Pembulatan tickSize 0,1 untuk BTCUSDT spot Bybit.
        assert_eq!(round_price(58_800.14, 1), 58_800.1);
        assert_eq!(round_price(58_800.16, 1), 58_800.2);
    }
}
