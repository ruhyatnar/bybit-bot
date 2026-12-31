//! DTO respons JSON bot-web yang dibaca UI. Hanya Deserialize; dipakai juga oleh
//! tes kontrak bot-web (`tests/ui_contract.rs`) agar bentuk JSON tidak bisa menyimpang.

use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiError {
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoginOk {
    pub ok: bool,
    pub username: String,
    pub csrf_token: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RiskParams {
    pub risk_per_trade: f64,
    pub max_daily_loss: f64,
    pub max_total_drawdown: f64,
    pub max_open_positions: u32,
    pub fee_rate: f64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StrategyParams {
    pub ema_fast: usize,
    pub ema_slow: usize,
    pub stop_loss_pct: f64,
    pub max_data_age_intervals: u64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RiskStateView {
    pub start_equity: f64,
    pub killed: bool,
    pub account_baseline: Option<f64>,
    pub bot_capital: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateView {
    pub username: String,
    pub csrf_token: String,
    pub session_expires_at: i64,
    pub checked_at: i64,
    pub mode: String,
    pub symbol: String,
    pub timeframe: String,
    pub live_trading: bool,
    pub bot_capital: Option<f64>,
    pub risk: RiskParams,
    pub strategy: StrategyParams,
    pub state_available: bool,
    pub state_status: String,
    pub state_message: Option<String>,
    pub risk_state: Option<RiskStateView>,
    pub db_connected: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Candle {
    pub time: i64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinePoint {
    pub time: i64,
    pub value: f64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandlesView {
    pub source: String,
    pub file: String,
    pub symbol: String,
    pub timeframe: String,
    pub ema_fast_period: usize,
    pub ema_slow_period: usize,
    pub last_ts: Option<i64>,
    pub candles: Vec<Candle>,
    pub ema_fast: Vec<LinePoint>,
    pub ema_slow: Vec<LinePoint>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Items<T> {
    pub items: Vec<T>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Position {
    pub id: i64,
    pub symbol: String,
    pub side: String,
    pub qty: f64,
    pub entry_price: f64,
    pub exit_price: Option<f64>,
    pub stop_price: Option<f64>,
    pub realized_pnl: Option<f64>,
    pub fees: f64,
    pub mode: String,
    pub opened_at: i64,
    pub closed_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Order {
    pub id: i64,
    pub client_order_id: String,
    pub venue_order_id: Option<String>,
    pub symbol: String,
    pub side: String,
    pub order_type: String,
    pub qty: f64,
    pub price: Option<f64>,
    pub status: String,
    pub mode: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditEntry {
    pub id: i64,
    pub at: i64,
    pub event: String,
    pub source: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PnlSummary {
    pub realized_pnl: f64,
    pub fees: f64,
    pub closed_positions: i64,
    pub wins: i64,
    pub open_positions: i64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KillOk {
    pub ok: bool,
    pub killed: bool,
    pub start_equity: f64,
    pub account_baseline: Option<f64>,
    pub bot_capital: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogoutOk {
    pub ok: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_with_nulls_parses() {
        let json = r#"{"username":"a","csrf_token":"t","session_expires_at":2,"checked_at":1,
            "mode":"demo","symbol":"BTCUSDT","timeframe":"1h","live_trading":false,"bot_capital":null,
            "risk":{"risk_per_trade":0.01,"max_daily_loss":0.03,"max_total_drawdown":0.1,"max_open_positions":1,"fee_rate":0.001},
            "strategy":{"ema_fast":20,"ema_slow":50,"stop_loss_pct":0.02,"max_data_age_intervals":2},
            "state_available":false,"state_status":"missing","state_message":"x","risk_state":null,"db_connected":false}"#;
        let s: StateView = serde_json::from_str(json).unwrap();
        assert!(s.risk_state.is_none() && s.bot_capital.is_none());
    }

    #[test]
    fn unknown_fields_are_rejected() {
        assert!(serde_json::from_str::<LogoutOk>(r#"{"ok":true,"x":1}"#).is_err());
    }

    #[test]
    fn items_wrapper_parses_audit() {
        let json = r#"{"items":[{"id":1,"at":5,"event":"e","source":"s","detail":"d"}]}"#;
        let v: Items<AuditEntry> = serde_json::from_str(json).unwrap();
        assert_eq!(v.items[0].at, 5);
    }
}
