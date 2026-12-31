//! Audit: jejak peristiwa dari database.

use leptos::prelude::*;

use super::{Cell, TableSpec, list_view, use_fetch};
use crate::format;
use crate::types::{AuditEntry, Items};

const AUDIT: TableSpec = TableSpec {
    caption: "Jejak audit",
    heads: &[
        ("Waktu (UTC)", false),
        ("Peristiwa", false),
        ("Sumber", false),
        ("Detail", false),
    ],
    empty_title: "Belum ada catatan audit.",
    empty_desc: "Database tersedia tetapi belum menyimpan peristiwa audit.",
};

fn audit_row(a: &AuditEntry) -> Vec<Cell> {
    vec![
        Cell::text(format::utc(a.at)),
        Cell::text(a.event.clone()),
        Cell::text(a.source.clone()),
        Cell::text(a.detail.clone()),
    ]
}

#[component]
pub fn Audit() -> impl IntoView {
    let audit = use_fetch::<Items<AuditEntry>>("/api/audit?limit=200");
    view! {
        <h1 class="page-title">"Audit"</h1>
        <section class="panel" aria-labelledby="audit-h">
            <h2 id="audit-h" class="panel-title">"Peristiwa terbaru"</h2>
            {list_view(audit, &AUDIT, "audit", audit_row)}
        </section>
    }
}
