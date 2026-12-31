//! Pengikat Lightweight Charts 5.4 lewat global `window.LightweightCharts` (tanpa snippet JS).

use serde::Serialize;
use serde_json::{Value, json};
use wasm_bindgen::prelude::*;
use web_sys::HtmlElement;

use crate::types::CandlesView;

#[wasm_bindgen]
extern "C" {
    type JsChart;
    type JsSeries;
    type JsTimeScale;

    #[wasm_bindgen(js_namespace = LightweightCharts, js_name = createChart)]
    fn create_chart(container: &HtmlElement, options: &JsValue) -> JsChart;

    #[wasm_bindgen(method, js_name = addSeries)]
    fn add_series(this: &JsChart, definition: &JsValue, options: &JsValue) -> JsSeries;
    #[wasm_bindgen(method, js_name = timeScale)]
    fn time_scale(this: &JsChart) -> JsTimeScale;
    #[wasm_bindgen(method)]
    fn remove(this: &JsChart);

    #[wasm_bindgen(method, js_name = setData)]
    fn set_data(this: &JsSeries, data: &JsValue);

    #[wasm_bindgen(method, js_name = fitContent)]
    fn fit_content(this: &JsTimeScale);

    #[wasm_bindgen(thread_local_v2, js_namespace = LightweightCharts, js_name = CandlestickSeries)]
    static CANDLESTICK_SERIES: JsValue;
    #[wasm_bindgen(thread_local_v2, js_namespace = LightweightCharts, js_name = LineSeries)]
    static LINE_SERIES: JsValue;
    #[wasm_bindgen(thread_local_v2, js_namespace = LightweightCharts, js_name = BaselineSeries)]
    static BASELINE_SERIES: JsValue;
}

/// Grafik hidup; harus dilepas dengan `remove` saat komponen dibuang.
pub struct Chart(JsChart);

impl Chart {
    pub fn remove(&self) {
        self.0.remove();
    }
}

#[derive(Serialize)]
struct Bar {
    time: i64,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
}

#[derive(Serialize)]
struct Point {
    time: i64,
    value: f64,
}

/// Skrip pustaka dimuat `defer`; bila tidak ada, UI menampilkan teks jujur.
pub fn available() -> bool {
    let window = leptos::prelude::window();
    js_sys::Reflect::get(&window, &JsValue::from_str("LightweightCharts"))
        .map(|v| v.is_object())
        .unwrap_or(false)
}

fn css_var(name: &str) -> String {
    let root = leptos::prelude::document()
        .document_element()
        .expect("html ada");
    leptos::prelude::window()
        .get_computed_style(&root)
        .ok()
        .flatten()
        .and_then(|s| s.get_property_value(name).ok())
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// Objek JS biasa (bukan Map), syarat Lightweight Charts.
fn to_js<T: Serialize + ?Sized>(value: &T) -> JsValue {
    value
        .serialize(&serde_wasm_bindgen::Serializer::json_compatible())
        .unwrap_or(JsValue::UNDEFINED)
}

fn base_options() -> Value {
    json!({
        "autoSize": true,
        "layout": {
            "background": { "type": "solid", "color": css_var("--surface") },
            "textColor": css_var("--muted"),
            "fontFamily": "Fira Sans, system-ui, sans-serif",
            // Logo bawaan menyisipkan <style> yang diblokir CSP; atribusi diganti `pages::chart_credit`.
            "attributionLogo": false,
        },
        "grid": {
            "vertLines": { "visible": false },
            "horzLines": { "color": css_var("--track") },
        },
        "rightPriceScale": { "borderColor": css_var("--line") },
        "timeScale": {
            "borderColor": css_var("--line"),
            "timeVisible": true,
            "secondsVisible": false,
            // autoSize baru tahu lebar setelah grafik dibuat, jadi fitContent awal bisa salah ukur.
            // Dengan kedua tepi terkunci, jarak bar minimum = lebar / jumlah titik, dihitung ulang tiap resize.
            "fixLeftEdge": true,
            "fixRightEdge": true,
        },
        // Gulir halaman tetap berjalan di atas grafik.
        "handleScroll": { "mouseWheel": false, "vertTouchDrag": false },
        "handleScale": { "mouseWheel": false },
    })
}

fn points(data: impl Iterator<Item = (i64, f64)>) -> JsValue {
    let list: Vec<Point> = data.map(|(time, value)| Point { time, value }).collect();
    to_js(&list)
}

/// Lilin plus EMA cepat (garis penuh) dan EMA lambat (putus-putus).
pub fn candles(container: &HtmlElement, view: &CandlesView) -> Chart {
    let chart = create_chart(container, &to_js(&base_options()));
    let (up, down, bg) = (css_var("--up"), css_var("--down"), css_var("--surface"));
    let candle_opts = json!({
        "upColor": bg, "borderUpColor": up, "wickUpColor": up,
        "downColor": down, "borderDownColor": down, "wickDownColor": down,
        "priceLineVisible": false, "lastValueVisible": false,
    });
    let candle_series = CANDLESTICK_SERIES.with(|def| chart.add_series(def, &to_js(&candle_opts)));
    let bars: Vec<Bar> = view
        .candles
        .iter()
        .map(|c| Bar {
            time: c.time,
            open: c.open,
            high: c.high,
            low: c.low,
            close: c.close,
        })
        .collect();
    candle_series.set_data(&to_js(&bars));

    let line = |color: String, style: u8| {
        to_js(&json!({
            "color": color, "lineWidth": 1, "lineStyle": style,
            "priceLineVisible": false, "lastValueVisible": false,
            "crosshairMarkerVisible": false,
        }))
    };
    let fast = LINE_SERIES.with(|def| chart.add_series(def, &line(css_var("--text"), 0)));
    fast.set_data(&points(view.ema_fast.iter().map(|p| (p.time, p.value))));
    let slow = LINE_SERIES.with(|def| chart.add_series(def, &line(css_var("--muted"), 2)));
    slow.set_data(&points(view.ema_slow.iter().map(|p| (p.time, p.value))));

    chart.time_scale().fit_content();
    Chart(chart)
}

/// PnL kumulatif dengan garis dasar di 0.
pub fn pnl(container: &HtmlElement, data: &[(i64, f64)]) -> Chart {
    let chart = create_chart(container, &to_js(&base_options()));
    let opts = json!({
        "baseValue": { "type": "price", "price": 0 },
        "topLineColor": css_var("--up"),
        "topFillColor1": css_var("--chart-up-fill"),
        "topFillColor2": css_var("--chart-up-fill"),
        "bottomLineColor": css_var("--down"),
        "bottomFillColor1": css_var("--chart-down-fill"),
        "bottomFillColor2": css_var("--chart-down-fill"),
        "lineWidth": 2,
        "priceLineVisible": false,
    });
    let series = BASELINE_SERIES.with(|def| chart.add_series(def, &to_js(&opts)));
    series.set_data(&points(data.iter().copied()));
    chart.time_scale().fit_content();
    Chart(chart)
}
