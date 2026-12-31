//! Ringkasan: kalimat keadaan bot, risiko, kill switch, grafik lilin, posisi terbuka.

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos::{ev, html};

use super::{Cell, Load, Problem, TableSpec, chart_credit, fact, list_view, loading, use_fetch};
use crate::api;
use crate::app::Ctx;
use crate::chart;
use crate::format;
use crate::headline::{self, Tone};
use crate::kill;
use crate::types::{CandlesView, Items, Position, StateView};

const POSITIONS: TableSpec = TableSpec {
    caption: "Posisi terbuka",
    heads: &[
        ("Simbol", false),
        ("Arah", false),
        ("Ukuran", true),
        ("Harga masuk", true),
        ("Stop-loss", true),
        ("Dibuka (UTC)", false),
    ],
    empty_title: "Tidak ada posisi terbuka.",
    empty_desc: "Belum ada posisi terbuka di database. Mesin belum menulis posisi.",
};

fn position_row(p: &Position) -> Vec<Cell> {
    vec![
        Cell::text(p.symbol.clone()),
        Cell::text(p.side.clone()),
        Cell::num(format::fixed(p.qty, 6)),
        Cell::num(format::fixed(p.entry_price, 2)),
        Cell::num(
            p.stop_price
                .map_or("-".to_string(), |v| format::fixed(v, 2)),
        ),
        Cell::text(format::utc(p.opened_at)),
    ]
}

fn headline_view(ctx: Ctx) -> impl IntoView {
    let line = move || match ctx.state.get() {
        Some(s) => {
            let h = headline::headline(
                &s.state_status,
                s.state_available,
                s.risk_state.as_ref().map(|r| r.killed),
                s.db_connected,
            );
            let class = match h.tone {
                Tone::Ok => "headline headline--ok",
                Tone::Warn => "headline headline--warn",
                Tone::Danger => "headline headline--danger",
            };
            (class, h.text)
        }
        None => match ctx.state_error.get() {
            Some(m) => (
                "headline headline--warn",
                format!("Status bot tidak dapat dimuat. {m}"),
            ),
            None => ("headline", "Memuat status bot...".to_string()),
        },
    };
    view! {
        <h1 class=move || line().0 aria-live="polite">{move || line().1}</h1>
    }
}

fn can_kill(s: &StateView) -> bool {
    let ok = match &s.risk_state {
        Some(r) => !r.killed,
        None => s.state_status == "missing",
    };
    ok && !s.csrf_token.is_empty()
}

fn risk_facts(s: StateView) -> impl IntoView {
    let rs = s.risk_state.clone();
    let killed = rs.as_ref().map(|r| r.killed);
    let kill_text = match killed {
        Some(true) => "AKTIF",
        Some(false) => "NONAKTIF",
        None => "Tidak tersedia",
    };
    let money = |v: Option<f64>, none: &str| v.map_or(none.to_string(), format::usdt);
    view! {
        <dl class="facts">
            {fact("Kill switch", kill_text)}
            {fact("Modal awal (start_equity)", rs.as_ref().map_or("-".to_string(), |r| {
                if r.killed && r.start_equity == 0.0 {
                    "Belum tercatat (kill sebelum bar pertama)".to_string()
                } else {
                    format::usdt(r.start_equity)
                }
            }))}
            {fact("Baseline akun", money(rs.as_ref().and_then(|r| r.account_baseline), "Tidak dipakai"))}
            {fact("Modal bot (bot_capital)", money(rs.as_ref().and_then(|r| r.bot_capital), "Tidak diset"))}
            {fact("Batas rugi harian (konfigurasi)", format::percent(s.risk.max_daily_loss))}
            {fact("Batas drawdown total (konfigurasi)", format::percent(s.risk.max_total_drawdown))}
        </dl>
        <p class="note">
            "Ekuitas saat ini dan rugi harian belum dilaporkan API, jadi jarak ke batas belum bisa ditampilkan. Angka batas di atas adalah nilai konfigurasi."
        </p>
        {s.state_message.map(|m| view! { <p class="note">{m}</p> })}
    }
}

#[component]
fn KillSwitch(dialog: NodeRef<html::Dialog>) -> impl IntoView {
    let ctx = expect_context::<Ctx>();
    let enabled = move || ctx.state.get().is_some_and(|s| can_kill(&s));
    let hint = move || match ctx.state.get() {
        Some(s) if s.risk_state.as_ref().is_some_and(|r| r.killed) => {
            "Kill switch sudah aktif; tidak ada endpoint un-kill lewat web."
        }
        Some(s) if can_kill(&s) => {
            "Konfirmasi dua langkah diperlukan sebelum menulis killed = true."
        }
        _ => {
            "Kill switch dinonaktifkan sampai file state valid tersedia. Sebelum bar pertama (file belum ada) kill switch tetap dapat dipakai. Dashboard tidak mengarang ekuitas."
        }
    };
    view! {
        <div class="kill-controls">
            <button
                type="button"
                class="btn btn--danger"
                disabled=move || !enabled()
                aria-describedby="kill-hint"
                on:click=move |_| {
                    if let Some(d) = dialog.get() {
                        let _ = d.show_modal();
                    }
                }
            >
                <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                    <path d="M12 2v10"/>
                    <path d="M18.4 6.6a9 9 0 1 1-12.8 0"/>
                </svg>
                "Kill Switch"
            </button>
            <p id="kill-hint" class="note">{hint}</p>
        </div>
    }
}

#[component]
fn KillDialog(dialog: NodeRef<html::Dialog>, notice: RwSignal<Option<String>>) -> impl IntoView {
    let ctx = expect_context::<Ctx>();
    let typed = RwSignal::new(String::new());
    let checked = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let error_ref = NodeRef::<html::P>::new();
    let input_ref = NodeRef::<html::Input>::new();
    let check_ref = NodeRef::<html::Input>::new();

    // Dialog dibuka ulang dari keadaan bersih.
    let reset = move || {
        typed.set(String::new());
        checked.set(false);
        error.set(None);
        if let Some(i) = input_ref.get_untracked() {
            i.set_value("");
        }
        if let Some(c) = check_ref.get_untracked() {
            c.set_checked(false);
        }
    };
    let close = move || {
        if let Some(d) = dialog.get_untracked() {
            d.close();
        }
    };
    Effect::new(move |_| {
        if error.get().is_some()
            && let Some(el) = error_ref.get()
        {
            let _ = el.focus();
        }
    });

    let submit = move |ev: ev::SubmitEvent| {
        ev.prevent_default();
        error.set(None);
        if !kill::confirmed(&typed.get_untracked(), checked.get_untracked()) {
            error.set(Some(
                "Ketik KILL dan centang kotak konfirmasi terlebih dahulu.".to_string(),
            ));
            return;
        }
        busy.set(true);
        spawn_local(async move {
            match api::kill().await {
                Ok(_) => {
                    notice.set(Some(
                        "Kill switch berhasil diaktifkan (killed = true ditulis secara atomik). Posisi terbuka akan ditutup (Action::Flatten) dalam beberapa detik (cek tiap 5 detik).".to_string(),
                    ));
                    close();
                    reset();
                    ctx.load_state();
                }
                Err(e) if e.status == 401 => {}
                Err(e) => error.set(Some(e.message)),
            }
            busy.set(false);
        });
    };

    view! {
        <dialog
            class="dialog"
            node_ref=dialog
            aria-labelledby="kill-title"
            aria-describedby="kill-desc"
            on:close=move |_| reset()
        >
            <form class="dialog-body" on:submit=submit novalidate>
                <h2 id="kill-title" class="dialog-title">"Aktifkan Kill Switch?"</h2>
                <p id="kill-desc" class="dialog-desc">
                    "Tindakan ini menulis " <code>"killed = true"</code>
                    " secara atomik ke file state risiko. Seluruh entry baru akan diblokir dan posisi terbuka akan ditutup ("
                    <code>"Action::Flatten"</code>
                    ") dalam beberapa detik (cek tiap 5 detik). Tidak tersedia tombol untuk membatalkan lewat dashboard."
                </p>
                <div class="field">
                    <label for="kill-input">"Ketik " <code>"KILL"</code> " untuk mengonfirmasi"</label>
                    <input
                        id="kill-input"
                        type="text"
                        class="input input--mono"
                        autocomplete="off"
                        spellcheck="false"
                        node_ref=input_ref
                        aria-invalid=move || error.get().is_some().then_some("true")
                        aria-describedby=move || error.get().is_some().then_some("kill-error")
                        on:input=move |ev| typed.set(event_target_value(&ev))
                    />
                </div>
                <div class="check-row">
                    <input
                        id="kill-check"
                        type="checkbox"
                        node_ref=check_ref
                        on:change=move |ev| checked.set(event_target_checked(&ev))
                    />
                    <label for="kill-check">
                        "Saya memahami kill switch memblokir entry baru, menutup posisi terbuka (Action::Flatten) dalam beberapa detik (cek tiap 5 detik), dan tidak dapat di-reset lewat antarmuka web."
                    </label>
                </div>
                <p id="kill-error" class="form-error" tabindex="-1" node_ref=error_ref hidden=move || error.get().is_none()>
                    {move || error.get().unwrap_or_default()}
                </p>
                <div class="dialog-actions">
                    <button type="button" class="btn" disabled=move || busy.get() on:click=move |_| close()>
                        "Batal"
                    </button>
                    <button
                        type="submit"
                        class="btn btn--danger"
                        disabled=move || busy.get() || !kill::confirmed(&typed.get(), checked.get())
                    >
                        {move || if busy.get() { "Mengaktifkan..." } else { "Aktifkan Kill Switch" }}
                    </button>
                </div>
            </form>
        </dialog>
    }
}

#[component]
fn CandleChart(data: CandlesView) -> impl IntoView {
    let ctx = expect_context::<Ctx>();
    let holder = NodeRef::<html::Div>::new();
    let handle = StoredValue::new_local(None::<chart::Chart>);
    let missing = !chart::available();
    let view_data = data.clone();

    let drop_chart = move || {
        handle.try_update_value(|h| {
            if let Some(c) = h.take() {
                c.remove();
            }
        });
    };
    Effect::new(move |_| {
        // Tema berganti: warna dibaca ulang saat grafik dibuat ulang.
        ctx.dark.track();
        let Some(el) = holder.get() else { return };
        drop_chart();
        if !missing && !view_data.candles.is_empty() {
            let c = chart::candles(&el, &view_data);
            handle.try_set_value(Some(c));
        }
    });
    on_cleanup(drop_chart);

    let last = data.last_ts.map_or("tidak ada".to_string(), format::utc);
    view! {
        {if missing {
            view! {
                <Problem
                    title="Pustaka grafik tidak termuat.".to_string()
                    desc="File /static/vendor/lightweight-charts-5.4.0.js tidak dapat dimuat browser.".to_string()
                />
            }
            .into_any()
        } else if data.candles.is_empty() {
            view! {
                <Problem
                    title="File CSV tidak berisi lilin.".to_string()
                    desc="Isi data_path dengan data OHLCV, lalu muat ulang.".to_string()
                />
            }
            .into_any()
        } else {
            view! {
                <ul class="legend">
                    <li><span class="swatch swatch--fast" aria-hidden="true"></span>{format!("EMA {} (garis penuh)", data.ema_fast_period)}</li>
                    <li><span class="swatch swatch--slow" aria-hidden="true"></span>{format!("EMA {} (garis putus-putus)", data.ema_slow_period)}</li>
                    <li>"Lilin naik berongga, lilin turun terisi"</li>
                </ul>
                <div class="chart" node_ref=holder></div>
                {chart_credit()}
            }
            .into_any()
        }}
        <p class="note">{format!("Sumber: file CSV {}, lilin terakhir {}. Bukan data live.", data.file, last)}</p>
    }
}

#[component]
pub fn Overview() -> impl IntoView {
    let ctx = expect_context::<Ctx>();
    let candles = use_fetch::<CandlesView>("/api/candles?limit=300");
    let positions = use_fetch::<Items<Position>>("/api/positions?open=true&limit=100");
    let notice = RwSignal::new(None::<String>);
    let dialog = NodeRef::<html::Dialog>::new();

    let killed = move || {
        ctx.state
            .get()
            .and_then(|s| s.risk_state)
            .is_some_and(|r| r.killed)
    };

    view! {
        {headline_view(ctx)}
        <Show when=killed fallback=|| ()>
            <section class="alarm" aria-labelledby="alarm-h">
                <h2 id="alarm-h" class="alarm-title">"Kill switch aktif"</h2>
                <p>
                    "Kill switch sudah aktif pada file state risiko. Seluruh entry baru diblokir dan posisi terbuka ditutup (Action::Flatten) dalam beberapa detik (cek tiap 5 detik) hingga di-reset manual pada host."
                </p>
            </section>
        </Show>
        <Show when=move || notice.get().is_some() fallback=|| ()>
            <p class="notice">{move || notice.get().unwrap_or_default()}</p>
        </Show>

        <section class="panel" aria-labelledby="risk-h">
            <h2 id="risk-h" class="panel-title">"Risiko dan kill switch"</h2>
            {move || match ctx.state.get() {
                Some(s) => risk_facts(s).into_any(),
                None => loading().into_any(),
            }}
            <KillSwitch dialog/>
        </section>
        <KillDialog dialog notice/>

        <section class="panel" aria-labelledby="chart-h">
            <h2 id="chart-h" class="panel-title">"Grafik harga"</h2>
            {move || match candles.get() {
                Load::Loading => loading().into_any(),
                Load::Failed(e) => view! {
                    <Problem
                        title=e.message.clone()
                        desc="Periksa data_path pada konfigurasi dan format CSV (ts,open,high,low,close,volume).".to_string()
                    />
                }
                .into_any(),
                Load::Ready(data) => view! { <CandleChart data/> }.into_any(),
            }}
        </section>

        <section class="panel" aria-labelledby="pos-h">
            <h2 id="pos-h" class="panel-title">"Posisi terbuka"</h2>
            {list_view(positions, &POSITIONS, "posisi", position_row)}
        </section>
    }
}
