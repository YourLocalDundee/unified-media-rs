//! Watch parties: the "join with code" button and modal, and the `/join` page.

use leptos::prelude::*;
use leptos_router::hooks::{use_navigate, use_query_map};
use serde_json::{json, Value};

use crate::{api, icons};

/// `/play/<media>?party=<code>` for a party the viewer has just joined.
async fn join(code: String) -> Result<String, String> {
    let joined: Value = api::post("/api/party/join", json!({ "joinCode": code }))
        .await
        .map_err(|e| e.to_string())?;
    Ok(format!(
        "/play/{}?party={}",
        joined["mediaId"].as_str().unwrap_or_default(),
        joined["joinCode"].as_str().unwrap_or_default()
    ))
}

/// The reference's `JoinByCodeModal`.
#[component]
pub fn JoinByCode(on_close: Callback<()>) -> impl IntoView {
    let code = RwSignal::new(String::new());
    let error = RwSignal::new(None::<String>);
    let navigate = use_navigate();
    let submit = Action::new(move |code: &String| {
        let code = code.clone();
        async move { join(code).await }
    });
    Effect::new(move |_| match submit.value().get() {
        Some(Ok(url)) => {
            on_close.run(());
            navigate(&url, Default::default());
        }
        Some(Err(message)) => error.set(Some(message)),
        None => {}
    });
    let go = move || {
        let trimmed = code.get_untracked().trim().to_owned();
        if !trimmed.is_empty() && !submit.pending().get_untracked() {
            error.set(None);
            submit.dispatch(trimmed);
        }
    };
    view! {
        <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4" on:click=move |_| on_close.run(())>
            <div
                role="dialog"
                aria-modal="true"
                on:click=|ev| ev.stop_propagation()
                class="w-full max-w-sm rounded-xl border border-zinc-700 bg-zinc-900 p-5"
            >
                <div class="mb-4 flex items-center justify-between">
                    <h3 class="text-base font-semibold text-white">"Join a watch party"</h3>
                    <button type="button" on:click=move |_| on_close.run(()) class="text-zinc-400 hover:text-white" aria-label="Close">
                        {icons::x("h-5 w-5")}
                    </button>
                </div>
                <input
                    bind:value=code
                    on:keydown=move |ev| if ev.key() == "Enter" { go() }
                    placeholder="Enter join code"
                    autofocus
                    class="w-full rounded-md bg-zinc-800 px-3 py-2 font-mono tracking-widest text-white placeholder-zinc-500 outline-none focus:ring-1 focus:ring-sky-600"
                />
                {move || error.get().map(|e| view! { <p class="mt-2 text-sm text-red-400">{e}</p> })}
                <button
                    type="button"
                    on:click=move |_| go()
                    disabled=move || submit.pending().get() || code.get().trim().is_empty()
                    class="mt-4 flex w-full items-center justify-center gap-2 rounded-md bg-sky-700 px-4 py-2 text-sm font-medium text-white transition-colors hover:bg-sky-600 disabled:opacity-60"
                >
                    {move || submit.pending().get().then(|| icons::loader2("h-4 w-4 animate-spin"))}
                    "Join"
                </button>
            </div>
        </div>
    }
}

#[component]
pub fn JoinPartyButton() -> impl IntoView {
    let open = RwSignal::new(false);
    view! {
        <button
            type="button"
            on:click=move |_| open.set(true)
            class="inline-flex items-center gap-2 rounded-md border border-border bg-card px-3 py-1.5 text-sm font-medium text-foreground transition-colors hover:bg-accent/40"
        >
            {icons::users("h-4 w-4")}
            "Join watch party"
        </button>
        <Show when=move || open.get()>
            <JoinByCode on_close=Callback::new(move |_| open.set(false)) />
        </Show>
    }
}

fn notice(title: &'static str, text: String) -> impl IntoView {
    view! {
        <div class="flex min-h-[70vh] items-center justify-center bg-zinc-950 p-4">
            <div class="rounded-xl border border-zinc-800 bg-zinc-900 p-6 text-center">
                <p class="text-lg font-semibold text-white">{title}</p>
                <p class="mt-1 text-sm text-zinc-400">{text}</p>
            </div>
        </div>
    }
}

/// `/join?code=…` — the link a host shares. A signed-in viewer joins and goes straight to the
/// party's player; anyone else picks a nickname and joins as a guest.
#[component]
pub fn Join() -> impl IntoView {
    let query = use_query_map();
    let auth = crate::auth::use_auth();
    let code = move || {
        query
            .with(|q| q.get("code"))
            .unwrap_or_default()
            .trim()
            .to_uppercase()
    };
    let member_error = RwSignal::new(None::<String>);
    let navigate = use_navigate();
    let member_join = Action::new(|code: &String| {
        let code = code.clone();
        async move { join(code).await }
    });
    {
        let navigate = navigate.clone();
        Effect::new(move |_| match member_join.value().get() {
            Some(Ok(url)) => navigate(&url, Default::default()),
            Some(Err(message)) => member_error.set(Some(message)),
            None => {}
        });
    }
    Effect::new(move |started: Option<bool>| {
        if started == Some(true) {
            return true;
        }
        match auth.user.get() {
            Some(Some(_)) if !code().is_empty() => {
                member_join.dispatch(code());
                true
            }
            Some(_) => true,
            None => false,
        }
    });

    let name = RwSignal::new(String::new());
    let guest_error = RwSignal::new(String::new());
    let guest_join = Action::new(move |_: &()| {
        let nickname = name.get_untracked().trim().to_owned();
        let nickname = if nickname.is_empty() {
            "Guest".to_owned()
        } else {
            nickname
        };
        let body = json!({ "joinCode": code(), "displayName": nickname });
        async move { api::post::<Value>("/api/party/guest-session", body).await }
    });
    Effect::new(move |_| match guest_join.value().get() {
        // A full load, so the page starts again under the guest session the answer set.
        Some(Ok(joined)) => crate::browser::reload_to(&format!(
            "/play/{}?party={}",
            joined["mediaId"].as_str().unwrap_or_default(),
            joined["joinCode"].as_str().unwrap_or_default()
        )),
        Some(Err(err)) if err.status == 0 => {
            guest_error.set("Network error. Please try again.".into())
        }
        Some(Err(err)) if err.status == 404 => {
            guest_error.set("This watch party may have ended or the link is invalid.".into())
        }
        Some(Err(err)) => guest_error.set(if err.message.is_empty() {
            "Failed to join. Please try again.".into()
        } else {
            err.message
        }),
        None => {}
    });
    let pending = guest_join.pending();

    view! {
        <Suspense fallback=|| view! { <crate::ui::Loading /> }>
            {move || {
                if code().is_empty() {
                    return notice("Invalid invite link", "No party code was provided.".into()).into_any();
                }
                match auth.user.get() {
                    None => view! { <crate::ui::Loading /> }.into_any(),
                    Some(Some(_)) => match member_error.get() {
                        Some(_) => notice("Party not found", "This watch party may have ended or the link is invalid.".into()).into_any(),
                        None => view! { <crate::ui::Loading /> }.into_any(),
                    },
                    Some(None) => view! {
                        <div class="flex min-h-[70vh] items-center justify-center bg-zinc-950 p-4">
                            <div class="w-full max-w-sm rounded-xl border border-zinc-800 bg-zinc-900 p-6 shadow-xl">
                                <h1 class="text-xl font-semibold text-white">"You're invited to a watch party"</h1>
                                <p class="mt-1 text-sm text-zinc-400">"Enter a nickname to join."</p>
                                <div class="mt-5 flex flex-col gap-3">
                                    <input
                                        type="text"
                                        bind:value=name
                                        on:keydown=move |ev| if ev.key() == "Enter" && !pending.get_untracked() { guest_join.dispatch(()); }
                                        placeholder="Guest"
                                        maxlength="32"
                                        class="w-full rounded-md border border-zinc-700 bg-zinc-800 px-3 py-2 text-sm text-white placeholder:text-zinc-500 outline-none focus:border-sky-500 focus:ring-1 focus:ring-sky-500"
                                        autofocus
                                    />
                                    <Show when=move || !guest_error.get().is_empty()>
                                        <p class="text-xs text-red-400">{move || guest_error.get()}</p>
                                    </Show>
                                    <button
                                        type="button"
                                        on:click=move |_| { guest_join.dispatch(()); }
                                        disabled=move || pending.get()
                                        class="rounded-md bg-sky-600 px-4 py-2 text-sm font-medium text-white transition-colors hover:bg-sky-500 disabled:opacity-60"
                                    >
                                        {move || if pending.get() { "Joining…" } else { "Join party" }}
                                    </button>
                                </div>
                            </div>
                        </div>
                    }
                        .into_any(),
                }
            }}
        </Suspense>
    }
}
