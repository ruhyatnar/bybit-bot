//! Sistem: konfigurasi aktif, integrasi, operator, dan sesi.

use leptos::prelude::*;

use super::{fact, loading};
use crate::app::Ctx;
use crate::format;
use crate::types::StateView;

fn state_status_text(s: &StateView) -> String {
    match s.state_status.as_str() {
        "ready" => "Terbaca (valid)".to_string(),
        "missing" => "Belum tersedia".to_string(),
        "unsafe" => "Ditolak (bukan file reguler yang aman)".to_string(),
        "corrupt" => "Ditolak (format tidak valid)".to_string(),
        "busy" => "Sedang dipakai proses lain".to_string(),
        "unreadable" => "Tidak dapat dibaca".to_string(),
        other => other.to_string(),
    }
}

fn body(s: StateView) -> impl IntoView {
    let capital = s
        .bot_capital
        .map_or("Seluruh ekuitas akun".to_string(), format::usdt);
    let state_line = match &s.state_message {
        Some(m) => format!("{}. {m}", state_status_text(&s)),
        None => state_status_text(&s),
    };
    view! {
        <section class="panel" aria-labelledby="cfg-h">
            <h2 id="cfg-h" class="panel-title">"Konfigurasi aktif"</h2>
            <dl class="facts">
                {fact("Mode", s.mode.to_uppercase())}
                {fact("Perdagangan live", if s.live_trading { "YA (LIVE)" } else { "Tidak" })}
                {fact("Simbol / timeframe", format!("{} / {}", s.symbol, s.timeframe))}
                {fact("Batas modal bot (bot_capital)", capital)}
                {fact("Risiko per trade", format::percent(s.risk.risk_per_trade))}
                {fact("Batas rugi harian", format::percent(s.risk.max_daily_loss))}
                {fact("Batas drawdown total", format::percent(s.risk.max_total_drawdown))}
                {fact("Posisi terbuka maksimum", s.risk.max_open_positions.to_string())}
                {fact("Biaya per order", format::percent(s.risk.fee_rate))}
                {fact("EMA cepat / lambat", format!("{} / {}", s.strategy.ema_fast, s.strategy.ema_slow))}
                {fact("Stop-loss", format::percent(s.strategy.stop_loss_pct))}
                {fact("Batas umur data", format!("{} interval", s.strategy.max_data_age_intervals))}
            </dl>
            <p class="note">
                "Ekuitas saat ini dan rugi harian belum dilaporkan API; batas di atas hanya nilai konfigurasi."
            </p>
        </section>
        <section class="panel" aria-labelledby="int-h">
            <h2 id="int-h" class="panel-title">"Integrasi"</h2>
            <dl class="facts">
                {fact("API dashboard", "Terhubung")}
                {fact("File state risiko", state_line)}
                {fact("PostgreSQL", if s.db_connected { "Terhubung" } else { "Belum terhubung" })}
            </dl>
        </section>
        <section class="panel" aria-labelledby="op-h">
            <h2 id="op-h" class="panel-title">"Operator dan sesi"</h2>
            <dl class="facts">
                {fact("Operator", s.username.clone())}
                {fact("Sesi berakhir", format::utc(s.session_expires_at))}
                {fact("Pemeriksaan terakhir", format::utc(s.checked_at))}
            </dl>
        </section>
    }
}

#[component]
pub fn System() -> impl IntoView {
    let ctx = expect_context::<Ctx>();
    view! {
        <h1 class="page-title">"Sistem"</h1>
        {move || match ctx.state.get() {
            Some(s) => body(s).into_any(),
            None => match ctx.state_error.get() {
                Some(m) => view! { <p class="notice">{format!("Status tidak dapat dimuat. {m}")}</p> }.into_any(),
                None => loading().into_any(),
            },
        }}
    }
}
