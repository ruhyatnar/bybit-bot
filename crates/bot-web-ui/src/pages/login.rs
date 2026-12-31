//! Tampilan /login.

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos::{ev, html};

use crate::api;

#[component]
pub fn Login() -> impl IntoView {
    let username = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let error_ref = NodeRef::<html::P>::new();
    let user_ref = NodeRef::<html::Input>::new();
    let pass_ref = NodeRef::<html::Input>::new();

    // Galat tidak memakai live region (hanya headline Ringkasan yang boleh); fokus dipindah ke galat.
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
        let user = username.get_untracked().trim().to_string();
        let pass = password.get_untracked();
        if user.is_empty() || pass.is_empty() {
            error.set(Some(
                "Isi nama pengguna dan kata sandi terlebih dahulu.".to_string(),
            ));
            return;
        }
        busy.set(true);
        spawn_local(async move {
            match api::login(&user, &pass).await {
                Ok(ok) => {
                    api::set_csrf(&ok.csrf_token);
                    let _ = window().location().assign("/");
                }
                Err(e) => {
                    let text = match (e.status, e.retry_after) {
                        (429, Some(secs)) => format!("{} Coba lagi dalam {secs} detik.", e.message),
                        _ => e.message,
                    };
                    error.set(Some(text));
                    password.set(String::new());
                    if let Some(el) = pass_ref.get_untracked() {
                        el.set_value("");
                    }
                    busy.set(false);
                }
            }
        });
    };

    view! {
        <main class="login-wrap">
            <section class="login-card" aria-labelledby="login-h">
                <h1 id="login-h" class="login-title">"Bybit Bot Monitor"</h1>
                <p class="login-sub">"Akses operator lokal untuk memantau bot spot."</p>
                <form class="form" on:submit=submit novalidate>
                    <div class="field">
                        <label for="username">"Nama pengguna"</label>
                        <input
                            id="username"
                            name="username"
                            type="text"
                            class="input"
                            autocomplete="username"
                            required
                            node_ref=user_ref
                            aria-invalid=move || error.get().is_some().then_some("true")
                            aria-describedby=move || error.get().is_some().then_some("login-error")
                            on:input=move |ev| username.set(event_target_value(&ev))
                        />
                    </div>
                    <div class="field">
                        <label for="password">"Kata sandi"</label>
                        <input
                            id="password"
                            name="password"
                            type="password"
                            class="input"
                            autocomplete="current-password"
                            required
                            node_ref=pass_ref
                            aria-invalid=move || error.get().is_some().then_some("true")
                            aria-describedby=move || error.get().is_some().then_some("login-error")
                            on:input=move |ev| password.set(event_target_value(&ev))
                        />
                    </div>
                    <p id="login-error" class="form-error" tabindex="-1" node_ref=error_ref hidden=move || error.get().is_none()>
                        {move || error.get().unwrap_or_default()}
                    </p>
                    <button type="submit" class="btn btn--primary" disabled=move || busy.get()>
                        {move || if busy.get() { "Memeriksa..." } else { "Masuk ke dashboard" }}
                    </button>
                </form>
                <p class="login-note">
                    "Kredensial dibaca dari variabel lingkungan server (" <code>"WEB_USERNAME"</code> " dan "
                    <code>"WEB_PASSWORD"</code> "). Sesi berlaku 12 jam melalui cookie " <code>"HttpOnly"</code>
                    " dan " <code>"SameSite=Strict"</code> "."
                </p>
            </section>
        </main>
    }
}
