//! The profile page's push-notification switch, the reference's `PushNotificationToggle`: ask the
//! browser for permission, subscribe this device with the server's VAPID key, and hand the
//! subscription to `/api/push/subscribe` (or take it back).

use leptos::prelude::*;
#[cfg(feature = "hydrate")]
use serde_json::Value;

#[cfg(feature = "hydrate")]
use crate::api;

#[cfg(feature = "hydrate")]
mod web {
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{
        Notification, PushSubscription, PushSubscriptionOptionsInit, ServiceWorkerRegistration,
    };

    pub fn supported() -> bool {
        let Some(window) = web_sys::window() else {
            return false;
        };
        let has =
            |name: &str| js_sys::Reflect::has(&window, &JsValue::from_str(name)).unwrap_or(false);
        let nav = window.navigator();
        js_sys::Reflect::has(&nav, &JsValue::from_str("serviceWorker")).unwrap_or(false)
            && has("PushManager")
            && has("Notification")
    }

    pub fn permission() -> String {
        match Notification::permission() {
            web_sys::NotificationPermission::Granted => "granted",
            web_sys::NotificationPermission::Denied => "denied",
            _ => "default",
        }
        .to_owned()
    }

    async fn registration() -> Result<ServiceWorkerRegistration, JsValue> {
        let window = web_sys::window().ok_or(JsValue::NULL)?;
        let ready = window.navigator().service_worker().ready()?;
        Ok(JsFuture::from(ready).await?.unchecked_into())
    }

    pub async fn current() -> Result<Option<PushSubscription>, JsValue> {
        let reg = registration().await?;
        let sub = JsFuture::from(reg.push_manager()?.get_subscription()?).await?;
        Ok(if sub.is_null() || sub.is_undefined() {
            None
        } else {
            Some(sub.unchecked_into())
        })
    }

    pub async fn request_permission() -> Result<String, JsValue> {
        JsFuture::from(Notification::request_permission()?).await?;
        Ok(permission())
    }

    fn key_bytes(base64: &str) -> js_sys::Uint8Array {
        let padded = format!("{base64}{}", "=".repeat((4 - base64.len() % 4) % 4))
            .replace('-', "+")
            .replace('_', "/");
        let raw = web_sys::window()
            .and_then(|w| w.atob(&padded).ok())
            .unwrap_or_default();
        let bytes: Vec<u8> = raw.chars().map(|c| c as u32 as u8).collect();
        js_sys::Uint8Array::from(bytes.as_slice())
    }

    /// Subscribe, returning the subscription as the JSON the server stores.
    pub async fn subscribe(vapid: &str) -> Result<String, JsValue> {
        let reg = registration().await?;
        let options = PushSubscriptionOptionsInit::new();
        options.set_user_visible_only(true);
        options.set_application_server_key(&key_bytes(vapid));
        let sub: PushSubscription =
            JsFuture::from(reg.push_manager()?.subscribe_with_options(&options)?)
                .await?
                .unchecked_into();
        let json = sub.to_json()?;
        Ok(js_sys::JSON::stringify(&json)?
            .as_string()
            .unwrap_or_default())
    }

    pub async fn unsubscribe(sub: &PushSubscription) -> Result<(), JsValue> {
        JsFuture::from(sub.unsubscribe()?).await?;
        Ok(())
    }
}

#[component]
pub fn PushToggle() -> impl IntoView {
    let status = RwSignal::new("loading");
    let subscribed = RwSignal::new(false);
    let permission = RwSignal::new("default".to_owned());
    let vapid = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(String::new());

    Effect::new(move |started: Option<()>| {
        if started.is_some() {
            return;
        }
        #[cfg(feature = "hydrate")]
        leptos::task::spawn_local(async move {
            if !web::supported() {
                status.set("unsupported");
                return;
            }
            let Ok(data) = api::get::<Value>("/api/push/vapid-public-key").await else {
                status.set("unsupported");
                return;
            };
            let Some(key) = data["key"]
                .as_str()
                .filter(|k| !k.is_empty())
                .map(str::to_owned)
            else {
                status.set("unconfigured");
                return;
            };
            vapid.set(Some(key));
            permission.set(web::permission());
            match web::current().await {
                Ok(sub) => {
                    subscribed.set(sub.is_some());
                    status.set("ready");
                }
                Err(_) => status.set("unsupported"),
            }
        });
    });

    let enable = move || {
        let Some(key) = vapid.get_untracked() else {
            return;
        };
        busy.set(true);
        error.set(String::new());
        #[cfg(feature = "hydrate")]
        leptos::task::spawn_local(async move {
            let outcome: Result<(), String> = async {
                let perm = web::request_permission()
                    .await
                    .map_err(|_| "Could not enable notifications.".to_owned())?;
                permission.set(perm.clone());
                if perm != "granted" {
                    return Err("Notification permission was not granted.".into());
                }
                let json = web::subscribe(&key)
                    .await
                    .map_err(|_| "Could not enable notifications.".to_owned())?;
                let body: Value = serde_json::from_str(&json)
                    .map_err(|_| "Could not enable notifications.".to_owned())?;
                api::post::<Value>("/api/push/subscribe", body)
                    .await
                    .map_err(|_| "Could not enable notifications.".to_owned())?;
                Ok(())
            }
            .await;
            match outcome {
                Ok(()) => subscribed.set(true),
                Err(e) => error.set(e),
            }
            busy.set(false);
        });
        #[cfg(not(feature = "hydrate"))]
        let _ = key;
    };
    let disable = move || {
        busy.set(true);
        error.set(String::new());
        #[cfg(feature = "hydrate")]
        leptos::task::spawn_local(async move {
            let outcome: Result<(), ()> = async {
                if let Some(sub) = web::current().await.map_err(|_| ())? {
                    let _ = api::post::<Value>(
                        "/api/push/unsubscribe",
                        serde_json::json!({ "endpoint": sub.endpoint() }),
                    )
                    .await;
                    web::unsubscribe(&sub).await.map_err(|_| ())?;
                }
                Ok(())
            }
            .await;
            match outcome {
                Ok(()) => subscribed.set(false),
                Err(()) => error.set("Could not disable notifications.".into()),
            }
            busy.set(false);
        });
    };

    view! {
        <section class="rounded-lg border border-border bg-card p-6 space-y-4">
            <div>
                <h2 class="text-lg font-semibold">"Push Notifications"</h2>
                <p class="text-xs text-muted-foreground mt-0.5">"Get a browser notification when a title you requested becomes available to watch."</p>
            </div>
            {move || match status.get() {
                "loading" => view! { <p class="text-sm text-muted-foreground">"Loading…"</p> }.into_any(),
                "unsupported" => view! { <p class="text-sm text-muted-foreground">"This browser does not support push notifications."</p> }.into_any(),
                "unconfigured" => view! { <p class="text-sm text-muted-foreground">"Push notifications are not configured on this server."</p> }.into_any(),
                _ => view! {
                    <div class="space-y-3">
                        <div class="flex items-center justify-between gap-4">
                            <div class="min-w-0">
                                <p class="text-sm font-medium">{move || if subscribed.get() { "Notifications are on for this device" } else { "Notifications are off" }}</p>
                                <p class="text-xs text-muted-foreground mt-0.5">{move || format!("Browser permission: {}", permission.get())}</p>
                            </div>
                            {move || if subscribed.get() {
                                view! { <button on:click=move |_| disable() disabled=move || busy.get() class="flex-shrink-0 rounded-md border border-border px-4 py-2 text-sm font-medium hover:bg-destructive hover:text-destructive-foreground hover:border-destructive transition-colors disabled:opacity-50">{move || if busy.get() { "Working…" } else { "Turn off" }}</button> }.into_any()
                            } else {
                                view! { <button on:click=move |_| enable() disabled=move || busy.get() || permission.get() == "denied" class="flex-shrink-0 rounded-md bg-primary text-primary-foreground px-4 py-2 text-sm font-medium hover:bg-primary/90 disabled:opacity-50 transition-colors">{move || if busy.get() { "Working…" } else { "Turn on" }}</button> }.into_any()
                            }}
                        </div>
                        <Show when=move || permission.get() == "denied" && !subscribed.get()>
                            <p class="text-xs text-muted-foreground">"Notifications are blocked in your browser settings. Re-enable them there to turn this on."</p>
                        </Show>
                        {move || (!error.get().is_empty()).then(|| view! { <p class="text-sm text-destructive">{error.get()}</p> })}
                    </div>
                }
                    .into_any(),
            }}
        </section>
    }
}
