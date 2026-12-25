//! The account pages outside settings: `/register` (closed, sends visitors home), `/forgot`,
//! `/reset-password?token=` and `/change-password` (the forced change after an admin reset).

use leptos::prelude::*;
use leptos_meta::Title;
use leptos_router::hooks::{use_navigate, use_query_map};
use serde_json::{json, Value};

use crate::api;
use crate::icons;

/// Public sign-up is closed; old links land home instead of on a 404, as in the reference.
#[component]
pub fn Register() -> impl IntoView {
    view! { <leptos_router::components::Redirect path="/" /> }
}

const FIELD: &str = "w-full rounded-lg border border-border bg-background px-4 py-2.5 text-sm focus:outline-none focus:ring-2 focus:ring-primary";
const SUBMIT: &str = "w-full flex items-center justify-center gap-2 rounded-lg bg-primary px-4 py-2.5 text-sm font-semibold text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition-colors";

fn page(
    title: &'static str,
    subtitle: impl IntoView + 'static,
    width: &'static str,
    body: impl IntoView + 'static,
) -> impl IntoView {
    view! {
        <div class="min-h-screen flex items-center justify-center bg-background p-4">
            <div class=format!("w-full {width}")>
                <div class="text-center mb-8">
                    <h1 class="text-3xl font-bold tracking-tight text-foreground">{title}</h1>
                    <p class="mt-2 text-sm text-muted-foreground">{subtitle}</p>
                </div>
                <div class="rounded-xl border border-border bg-card p-8 shadow-lg">{body}</div>
            </div>
        </div>
    }
}

fn eye_input(value: RwSignal<String>, placeholder: &'static str, autofocus: bool) -> impl IntoView {
    let show = RwSignal::new(false);
    view! {
        <div class="relative">
            <input type=move || if show.get() { "text" } else { "password" } required autofocus=autofocus bind:value=value placeholder=placeholder class=format!("{FIELD} pr-10 text-foreground") />
            <button type="button" on:click=move |_| show.update(|s| *s = !*s) class="absolute right-3 top-1/2 -translate-y-1/2 text-muted-foreground hover:text-foreground">
                {move || if show.get() { icons::eye_off("h-4 w-4").into_any() } else { icons::eye("h-4 w-4").into_any() }}
            </button>
        </div>
    }
}

fn rule_list(rules: Vec<(bool, &'static str)>) -> impl IntoView {
    view! {
        <ul class="mt-2 space-y-1">
            {rules.into_iter().map(|(pass, label)| view! {
                <li class=format!("flex items-center gap-1.5 text-xs {}", if pass { "text-green-400 [[data-theme=light]_&]:text-green-700" } else { "text-red-400 [[data-theme=light]_&]:text-red-700" })>
                    {if pass { icons::check("h-3 w-3").into_any() } else { icons::x("h-3 w-3").into_any() }}
                    {label}
                </li>
            }).collect_view()}
        </ul>
    }
}

fn match_note(new: RwSignal<String>, confirm: RwSignal<String>) -> impl IntoView {
    move || {
        let c = confirm.get();
        (!c.is_empty()).then(|| {
            let ok = c == new.get();
            view! { <p class=format!("mt-1 text-xs {}", if ok { "text-green-400 [[data-theme=light]_&]:text-green-700" } else { "text-red-400 [[data-theme=light]_&]:text-red-700" })>{if ok { "Passwords match" } else { "Passwords do not match" }}</p> }
        })
    }
}

/// A refusal's text: um-api's list of reasons arrives one per line.
fn reasons(e: &api::ApiError, fallback: &str) -> (String, Vec<String>) {
    if e.status == 0 {
        return ("An unexpected error occurred.".into(), Vec::new());
    }
    let lines: Vec<String> = e.message.lines().map(str::to_owned).collect();
    if lines.len() > 1 {
        (String::new(), lines)
    } else if e.message.is_empty() {
        (fallback.to_owned(), Vec::new())
    } else {
        (e.message.clone(), Vec::new())
    }
}

/// No answer, too many tries, or a server fault: no mail went out, whoever asked.
fn not_sent(status: u16) -> bool {
    status == 0 || status == 429 || status >= 500
}

#[component]
pub fn Forgot() -> impl IntoView {
    let email = RwSignal::new(String::new());
    let loading = RwSignal::new(false);
    let sent = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let submit = move || {
        loading.set(true);
        error.set(String::new());
        let body = json!({ "email": email.get_untracked() });
        leptos::task::spawn_local(async move {
            // The answer is the same whether or not the address is registered; only a mail that
            // was never tried is worth reporting.
            match api::post::<Value>("/api/auth/forgot-password", body).await {
                Err(e) if not_sent(e.status) => error.set(if e.status == 429 {
                    "Too many tries. Wait a few minutes, then try again.".into()
                } else {
                    "An unexpected error occurred. Please try again.".into()
                }),
                _ => sent.set(true),
            }
            loading.set(false);
        });
    };
    let subtitle = move || {
        if sent.get() {
            "Check your email for a reset link."
        } else {
            "Enter your email and we'll send you a reset link."
        }
    };
    let body = move || {
        if sent.get() {
            view! {
                <div class="text-center space-y-4">
                    <div class="mx-auto flex h-14 w-14 items-center justify-center rounded-full bg-green-500/10">{icons::check_circle2("h-7 w-7 text-green-400 [[data-theme=light]_&]:text-green-700")}</div>
                    <div>
                        <p class="text-sm text-foreground font-medium">"Reset link sent"</p>
                        <p class="text-xs text-muted-foreground mt-1">"If " <strong>{email.get()}</strong> " is registered, a reset link will arrive within a few minutes. Check your spam folder."</p>
                        <p class="text-xs text-yellow-400 [[data-theme=light]_&]:text-yellow-800 mt-2">"No SMTP configured? Check Docker logs for the link."</p>
                    </div>
                    <a href="/" class="block text-sm text-primary hover:underline">"← Back home"</a>
                </div>
            }
                .into_any()
        } else {
            view! {
                <form class="space-y-5" on:submit=move |ev| { ev.prevent_default(); submit(); }>
                    <div>
                        <label class="block text-sm font-medium text-foreground mb-1.5">"Email Address"</label>
                        <div class="relative">
                            {icons::mail("absolute left-3 top-1/2 -translate-y-1/2 h-4 w-4 text-muted-foreground")}
                            <input type="email" required bind:value=email placeholder="you@example.com" class="w-full rounded-lg border border-border bg-background pl-10 pr-4 py-2.5 text-sm focus:outline-none focus:ring-2 focus:ring-primary" />
                        </div>
                    </div>
                    {move || (!error.get().is_empty()).then(|| view! { <div class="rounded-lg bg-red-400/10 px-3 py-2 text-sm text-red-400 [[data-theme=light]_&]:text-red-700">{error.get()}</div> })}
                    <button type="submit" disabled=move || loading.get() || email.get().is_empty() class=SUBMIT>
                        {move || loading.get().then(|| icons::loader2("h-4 w-4 animate-spin"))}
                        {move || if loading.get() { "Sending…" } else { "Send Reset Link" }}
                    </button>
                    <p class="text-center text-sm text-muted-foreground"><a href="/" class="text-primary hover:underline">"← Back home"</a></p>
                </form>
            }
                .into_any()
        }
    };
    view! {
        <Title text="Reset Password — Unified Media" />
        {page("Reset Password", subtitle, "max-w-sm", body)}
    }
}

#[component]
pub fn ResetPassword() -> impl IntoView {
    let query = use_query_map();
    let token = move || query.with(|q| q.get("token").unwrap_or_default());
    let navigate = use_navigate();
    let nav = navigate.clone();
    Effect::new(move |_| {
        if token().is_empty() {
            nav(
                "/forgot",
                leptos_router::NavigateOptions {
                    replace: true,
                    ..Default::default()
                },
            );
        }
    });
    let password = RwSignal::new(String::new());
    let confirm = RwSignal::new(String::new());
    let loading = RwSignal::new(false);
    let done = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let field_errors = RwSignal::new(Vec::<String>::new());
    let rules = move || {
        let p = password.get();
        vec![
            (p.chars().count() >= 8, "At least 8 characters"),
            (p.chars().any(char::is_uppercase), "Uppercase letter"),
            (p.chars().any(|c| c.is_ascii_digit()), "Number"),
            (
                p.chars()
                    .any(|c| !c.is_alphanumeric() && !c.is_whitespace()),
                "Special character",
            ),
        ]
    };
    let can_submit = move || {
        rules().iter().all(|r| r.0) && !confirm.get().is_empty() && password.get() == confirm.get()
    };
    let submit = move || {
        loading.set(true);
        error.set(String::new());
        field_errors.set(Vec::new());
        let body = json!({ "token": token(), "password": password.get_untracked(), "confirmPassword": confirm.get_untracked() });
        leptos::task::spawn_local(async move {
            match api::post::<Value>("/api/auth/reset-password", body).await {
                Ok(_) => done.set(true),
                Err(e) => {
                    let (msg, list) = reasons(&e, "Reset failed.");
                    error.set(msg);
                    field_errors.set(list);
                }
            }
            loading.set(false);
        });
    };
    let body = move || {
        let navigate = navigate.clone();
        if done.get() {
            return view! {
                <div class="text-center space-y-4">
                    <div class="mx-auto flex h-14 w-14 items-center justify-center rounded-full bg-green-500/10">{icons::check_circle2("h-7 w-7 text-green-400 [[data-theme=light]_&]:text-green-700")}</div>
                    <div>
                        <p class="font-medium text-foreground">"Password reset successfully"</p>
                        <p class="text-xs text-muted-foreground mt-1">"All other sessions have been signed out."</p>
                    </div>
                    <button on:click=move |_| navigate("/", Default::default()) class="w-full rounded-lg bg-primary px-4 py-2.5 text-sm font-semibold text-primary-foreground hover:bg-primary/90 transition-colors">"Continue to sign in"</button>
                </div>
            }
                .into_any();
        }
        view! {
            <form class="space-y-5" on:submit=move |ev| { ev.prevent_default(); submit(); }>
                <div>
                    <label class="block text-sm font-medium text-foreground mb-1.5">"New Password"</label>
                    {eye_input(password, "••••••••", true)}
                    {move || (!password.get().is_empty()).then(|| rule_list(rules()))}
                </div>
                <div>
                    <label class="block text-sm font-medium text-foreground mb-1.5">"Confirm New Password"</label>
                    {eye_input(confirm, "••••••••", false)}
                    {match_note(password, confirm)}
                </div>
                {move || (!error.get().is_empty()).then(|| view! { <div class="rounded-lg bg-red-400/10 px-3 py-2 text-sm text-red-400 [[data-theme=light]_&]:text-red-700">{error.get()}</div> })}
                {move || field_errors.get().into_iter().map(|e| view! { <p class="text-sm text-red-400 [[data-theme=light]_&]:text-red-700">{e}</p> }).collect_view()}
                <button type="submit" disabled=move || !can_submit() || loading.get() class=SUBMIT>
                    {move || loading.get().then(|| icons::loader2("h-4 w-4 animate-spin"))}
                    {move || if loading.get() { "Resetting…" } else { "Set New Password" }}
                </button>
            </form>
        }
            .into_any()
    };
    view! {
        <Title text="Set New Password — Unified Media" />
        {page("Set New Password", "Choose a strong password for your account.", "max-w-sm", body)}
    }
}

#[component]
pub fn ChangePassword() -> impl IntoView {
    let current = RwSignal::new(String::new());
    let new_pw = RwSignal::new(String::new());
    let confirm = RwSignal::new(String::new());
    let loading = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let field_errors = RwSignal::new(Vec::<String>::new());
    let success = RwSignal::new(false);
    let rules = move || {
        // The same four rules the server checks (um-auth `password::validate`).
        let p = new_pw.get();
        vec![
            (p.chars().count() >= 8, "At least 8 characters"),
            (
                p.chars().any(char::is_uppercase),
                "At least one uppercase letter",
            ),
            (p.chars().any(|c| c.is_ascii_digit()), "At least one number"),
            (
                p.chars()
                    .any(|c| !c.is_alphanumeric() && !c.is_whitespace()),
                "At least one special character",
            ),
        ]
    };
    let can_submit = move || {
        !current.get().is_empty()
            && rules().iter().all(|r| r.0)
            && !confirm.get().is_empty()
            && new_pw.get() == confirm.get()
    };
    let submit = move || {
        loading.set(true);
        error.set(String::new());
        field_errors.set(Vec::new());
        let body = json!({ "currentPassword": current.get_untracked(), "newPassword": new_pw.get_untracked() });
        leptos::task::spawn_local(async move {
            match api::post::<Value>("/api/auth/change-password", body).await {
                Ok(_) => {
                    success.set(true);
                    // A full load, so the viewer is fetched again: the one held here still owes
                    // the change, and every signed-in page would send it back to this one.
                    crate::browser::after(1500, || crate::browser::reload_to("/"));
                }
                Err(e) => {
                    let (msg, list) = reasons(&e, "Failed to change password.");
                    error.set(msg);
                    field_errors.set(list);
                }
            }
            loading.set(false);
        });
    };
    let body = move || {
        if success.get() {
            return view! {
                <div class="text-center">
                    {icons::check("h-10 w-10 text-green-500 [[data-theme=light]_&]:text-green-700 mx-auto mb-3")}
                    <p class="text-foreground font-medium">"Password changed successfully!"</p>
                    <p class="text-sm text-muted-foreground mt-1">"Redirecting…"</p>
                </div>
            }
            .into_any();
        }
        view! {
            <form class="space-y-5" on:submit=move |ev| { ev.prevent_default(); submit(); }>
                <div>
                    <label class="block text-sm font-medium text-foreground mb-1.5">"Current Password"</label>
                    {eye_input(current, "", false)}
                </div>
                <div>
                    <label class="block text-sm font-medium text-foreground mb-1.5">"New Password"</label>
                    {eye_input(new_pw, "", false)}
                    {move || (!new_pw.get().is_empty()).then(|| rule_list(rules()))}
                </div>
                <div>
                    <label class="block text-sm font-medium text-foreground mb-1.5">"Confirm New Password"</label>
                    <input type="password" required bind:value=confirm class=format!("{FIELD} text-foreground") />
                    {match_note(new_pw, confirm)}
                </div>
                {move || (!error.get().is_empty() || !field_errors.get().is_empty()).then(|| view! {
                    <div class="rounded-lg bg-red-400/10 px-3 py-2 text-sm text-red-400 [[data-theme=light]_&]:text-red-700">
                        {(!error.get().is_empty()).then(|| view! { <p>{error.get()}</p> })}
                        {field_errors.get().into_iter().map(|e| view! { <p>{e}</p> }).collect_view()}
                    </div>
                })}
                <button type="submit" disabled=move || !can_submit() || loading.get() class=SUBMIT>
                    {move || loading.get().then(|| icons::loader2("h-4 w-4 animate-spin"))}
                    {move || if loading.get() { "Saving…" } else { "Change Password" }}
                </button>
            </form>
        }
            .into_any()
    };
    view! {
        <Title text="Change Password — Unified Media" />
        <div class="min-h-screen flex items-center justify-center bg-background p-4">
            <div class="w-full max-w-md">
                <div class="text-center mb-8">
                    <h1 class="text-2xl font-bold text-foreground">"Change Password"</h1>
                    <p class="mt-2 text-sm text-muted-foreground">"Choose a new secure password"</p>
                </div>
                <div class="rounded-xl border border-border bg-card p-8">{body}</div>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reset_mail_that_was_never_tried_is_not_called_sent() {
        for status in [0, 429, 500, 503] {
            assert!(not_sent(status), "{status}");
        }
        // Whether the address is known stays unsaid.
        assert!(!not_sent(400));
        assert!(!not_sent(404));
    }

    #[test]
    fn reasons_split_lists() {
        let e = api::ApiError {
            status: 400,
            message: "Too short\nNo uppercase".into(),
        };
        assert_eq!(reasons(&e, "x").1.len(), 2);
        let e = api::ApiError {
            status: 401,
            message: "Current password is incorrect".into(),
        };
        assert_eq!(reasons(&e, "x").0, "Current password is incorrect");
        let e = api::ApiError {
            status: 0,
            message: String::new(),
        };
        assert_eq!(reasons(&e, "x").0, "An unexpected error occurred.");
    }
}
