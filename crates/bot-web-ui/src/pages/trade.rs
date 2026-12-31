//! Trade: ringkasan PnL, grafik PnL kumulatif, posisi tertutup, dan order.

use leptos::html;
use leptos::prelude::*;

use super::{
    Cell, Load, Problem, TableSpec, chart_credit, db_problem, fact, list_view, loading, use_fetch,
};
use crate::app::Ctx;
use crate::chart;
use crate::format;
use crate::pnl;
use crate::types::{Items, Order, PnlSummary, Position};

const CLOSED_LIMIT: usize = 500;

const CLOSED: TableSpec = TableSpec {
    caption: "Posisi tertutup",
    heads: &[
        ("Ditutup (UTC)", false),
        ("Simbol", false),
        ("Arah", false),
        ("Ukuran", true),
        ("Masuk", true),
        ("Keluar", true),
        ("PnL (USDT)", true),
        ("Biaya (USDT)", true),
    ],
    empty_title: "Belum ada posisi tertutup.",
    empty_desc: "Database tersedia tetapi belum menyimpan posisi tertutup. Mesin belum menulis posisi.",
};

const ORDERS: TableSpec = TableSpec {
    caption: "Order",
    heads: &[
        ("Dibuat (UTC)", false),
        ("Simbol", false),
        ("Sisi", false),
        ("Tipe", false),
        ("Harga", true),
        ("Jumlah", true),
        ("Status", false),
    ],
    empty_title: "Belum ada order tersimpan.",
    empty_desc: "Database tersedia tetapi belum menyimpan order. Log eksekusi tidak direkayasa di frontend.",
};

fn closed_row(p: &Position) -> Vec<Cell> {
    vec![
        Cell::text(p.closed_at.map_or("-".to_string(), format::utc)),
        Cell::text(p.symbol.clone()),
        Cell::text(p.side.clone()),
        Cell::num(format::fixed(p.qty, 6)),
        Cell::num(format::fixed(p.entry_price, 2)),
        Cell::num(
            p.exit_price
                .map_or("-".to_string(), |v| format::fixed(v, 2)),
        ),
        p.realized_pnl.map_or(Cell::num("-"), |v| Cell::pnl(v, 2)),
        Cell::num(format::fixed(p.fees, 2)),
    ]
}

fn order_row(o: &Order) -> Vec<Cell> {
    vec![
        Cell::text(format::utc(o.created_at)),
        Cell::text(o.symbol.clone()),
        Cell::text(o.side.clone()),
        Cell::text(o.order_type.clone()),
        Cell::num(o.price.map_or("-".to_string(), |v| format::fixed(v, 2))),
        Cell::num(format::fixed(o.qty, 6)),
        Cell::text(o.status.clone()),
    ]
}

fn summary(p: &PnlSummary) -> impl IntoView {
    let rate = if p.closed_positions > 0 {
        format!("{:.1}%", p.wins as f64 * 100.0 / p.closed_positions as f64)
    } else {
        "-".to_string()
    };
    let pnl_class = if p.realized_pnl < 0.0 {
        "neg"
    } else if p.realized_pnl > 0.0 {
        "pos"
    } else {
        ""
    };
    view! {
        <dl class="facts">
            {fact("PnL terealisasi", view! { <span class=pnl_class>{format::signed_usdt(p.realized_pnl)}</span> })}
            {fact("Total biaya", format::usdt(p.fees))}
            {fact("Posisi tertutup", p.closed_positions.to_string())}
            {fact("Posisi menang", format!("{} ({rate})", p.wins))}
            {fact("Posisi terbuka", p.open_positions.to_string())}
        </dl>
    }
}

#[component]
fn PnlChart(positions: Vec<Position>) -> impl IntoView {
    let ctx = expect_context::<Ctx>();
    let points = pnl::cumulative(&positions);
    let truncated = positions.len() >= CLOSED_LIMIT;
    let holder = NodeRef::<html::Div>::new();
    let handle = StoredValue::new_local(None::<chart::Chart>);
    let missing = !chart::available();
    let has_points = !points.is_empty();

    let drop_chart = move || {
        handle.try_update_value(|h| {
            if let Some(c) = h.take() {
                c.remove();
            }
        });
    };
    Effect::new(move |_| {
        ctx.dark.track();
        let Some(el) = holder.get() else { return };
        drop_chart();
        if !missing && has_points {
            handle.try_set_value(Some(chart::pnl(&el, &points)));
        }
    });
    on_cleanup(drop_chart);

    if missing {
        view! {
            <Problem
                title="Pustaka grafik tidak termuat.".to_string()
                desc="File /static/vendor/lightweight-charts-5.4.0.js tidak dapat dimuat browser.".to_string()
            />
        }
        .into_any()
    } else if !has_points {
        view! {
            <Problem
                title="Belum ada posisi tertutup dengan PnL.".to_string()
                desc="Grafik dihitung dari posisi tertutup di database; tidak ada kurva yang dikarang.".to_string()
            />
        }
        .into_any()
    } else {
        view! {
            <div class="chart" node_ref=holder></div>
            <p class="note">
                {if truncated {
                    format!("Kumulatif dari {CLOSED_LIMIT} posisi tertutup terbaru saja, sehingga bisa berbeda dari total PnL. Waktu dalam UTC.")
                } else {
                    "Kumulatif PnL terealisasi per waktu penutupan posisi, dalam UTC.".to_string()
                }}
            </p>
            {chart_credit()}
        }
        .into_any()
    }
}

#[component]
pub fn Trade() -> impl IntoView {
    let pnl_sum = use_fetch::<PnlSummary>("/api/pnl");
    let closed = use_fetch::<Items<Position>>("/api/positions?open=false&limit=500");
    let orders = use_fetch::<Items<Order>>("/api/trades?limit=100");

    view! {
        <h1 class="page-title">"Trade"</h1>
        <section class="panel" aria-labelledby="pnl-h">
            <h2 id="pnl-h" class="panel-title">"Ringkasan PnL"</h2>
            {move || match pnl_sum.get() {
                Load::Loading => loading().into_any(),
                Load::Failed(e) => db_problem(&e, "ringkasan PnL"),
                Load::Ready(p) => summary(&p).into_any(),
            }}
        </section>
        <section class="panel" aria-labelledby="curve-h">
            <h2 id="curve-h" class="panel-title">"PnL kumulatif"</h2>
            {move || match closed.get() {
                Load::Loading => loading().into_any(),
                Load::Failed(e) => db_problem(&e, "posisi tertutup"),
                Load::Ready(list) => view! { <PnlChart positions=list.items/> }.into_any(),
            }}
        </section>
        <section class="panel" aria-labelledby="closed-h">
            <h2 id="closed-h" class="panel-title">"Posisi tertutup"</h2>
            {list_view(closed, &CLOSED, "posisi tertutup", closed_row)}
        </section>
        <section class="panel" aria-labelledby="orders-h">
            <h2 id="orders-h" class="panel-title">"Order"</h2>
            {list_view(orders, &ORDERS, "order", order_row)}
        </section>
    }
}
