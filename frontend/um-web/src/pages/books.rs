//! `/books` — find a book on Open Library and ask for it as an ebook or an audiobook; see what is
//! on its way and what is in the Books folder.
//!
//! The app gets the file and keeps it in the Books folder on the server; reading or listening
//! happens in another app.

use leptos::prelude::*;
use leptos_meta::Title;
use leptos_router::hooks::{use_navigate, use_query_map};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::api;
use crate::auth::use_auth;
use crate::pages::SignedIn;
use crate::ui::{enc, load_failed, LoadError, Loading};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Mark {
    id: i64,
    format: String,
    status: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Hit {
    work_key: String,
    title: String,
    author: Option<String>,
    year: Option<i64>,
    cover_id: Option<i64>,
    requests: Vec<Mark>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Book {
    id: i64,
    user_id: String,
    username: String,
    work_key: String,
    title: String,
    author: Option<String>,
    year: Option<i64>,
    cover_id: Option<i64>,
    format: String,
    status: String,
    release_title: Option<String>,
    file_path: Option<String>,
}

fn cover(cover_id: Option<i64>, size: &str) -> Option<String> {
    cover_id.map(|id| format!("https://covers.openlibrary.org/b/id/{id}-{size}.jpg"))
}

fn format_label(format: &str) -> &'static str {
    if format == "audiobook" {
        "Audiobook"
    } else {
        "Ebook"
    }
}

fn status_label(status: &str) -> (&'static str, &'static str) {
    match status {
        "pending" => (
            "Waiting for approval",
            "bg-yellow-500/15 text-yellow-400 light:text-yellow-800",
        ),
        "approved" => (
            "Searching",
            "bg-blue-500/15 text-blue-400 light:text-blue-700",
        ),
        "grabbed" => (
            "Downloading",
            "bg-indigo-500/15 text-indigo-300 light:text-indigo-700",
        ),
        "available" => (
            "In the library",
            "bg-green-500/15 text-green-400 light:text-green-700",
        ),
        "declined" => ("Declined", "bg-red-500/15 text-red-400 light:text-red-700"),
        _ => ("Unknown", "bg-zinc-700 text-zinc-300"),
    }
}

#[component]
pub fn Books() -> impl IntoView {
    let query = use_query_map();
    let q = Memo::new(move |_| {
        query.with(|p| p.get("q").map(|q| q.trim().to_owned()).unwrap_or_default())
    });
    // Bumped after every change, so both lists read again.
    let version = RwSignal::new(0u32);
    // Made here, before the signed-in gate: a resource made inside it is numbered differently on
    // the server than in the browser, and a release build then cannot take the page over.
    let hits = Resource::new(
        move || (q.get(), version.get()),
        |(q, _)| async move {
            if q.is_empty() {
                return None;
            }
            Some(api::get::<Vec<Hit>>(format!("/api/books/search?q={}", enc(&q))).await)
        },
    );
    let books = Resource::new(
        move || version.get(),
        |_| async move { api::get::<Vec<Book>>("/api/books").await },
    );

    view! {
        <Title text="Books — Unified Media" />
        <SignedIn>
            <BooksPage q=q hits=hits books=books version=version />
        </SignedIn>
    }
}

type HitsResource = Resource<Option<Result<Vec<Hit>, api::ApiError>>>;

#[component]
fn BooksPage(
    q: Memo<String>,
    hits: HitsResource,
    books: Resource<Result<Vec<Book>, api::ApiError>>,
    version: RwSignal<u32>,
) -> impl IntoView {
    let auth = use_auth();
    let is_admin = move || auth.is_admin();
    let navigate = use_navigate();
    let value = RwSignal::new(q.get_untracked());
    let message = RwSignal::new(String::new());
    let busy = RwSignal::new(false);

    let submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let term = value.get_untracked().trim().to_owned();
        let target = if term.is_empty() {
            "/books".to_owned()
        } else {
            format!("/books?q={}", enc(&term))
        };
        navigate(&target, Default::default());
    };

    let request = move |hit: Hit, format: &'static str| {
        busy.set(true);
        message.set(String::new());
        leptos::task::spawn_local(async move {
            let body = json!({
                "workKey": hit.work_key,
                "title": hit.title,
                "author": hit.author,
                "year": hit.year,
                "coverId": hit.cover_id,
                "format": format,
            });
            match api::post::<Value>("/api/books", body).await {
                Ok(_) => version.update(|v| *v += 1),
                Err(err) => message.set(err.to_string()),
            }
            busy.set(false);
        });
    };
    let clicks = crate::ui::DoubleClick::new();
    let act = move |method: api::Method, path: String, confirm: Option<String>| {
        if let Some(question) = confirm {
            if !crate::browser::confirm(&question) {
                return;
            }
        } else if clicks.is_second() {
            return;
        }
        busy.set(true);
        message.set(String::new());
        leptos::task::spawn_local(async move {
            match api::write::<Value>(method, path, None).await {
                Ok(answer) => {
                    if let Some(errors) = answer["errors"].as_array().filter(|e| !e.is_empty()) {
                        message.set(format!(
                            "Deleted, with problems: {}",
                            errors
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join("; ")
                        ));
                    }
                    version.update(|v| *v += 1);
                }
                Err(err) => message.set(err.to_string()),
            }
            busy.set(false);
        });
    };

    view! {
        <div class="min-h-screen bg-background text-foreground">
            <div class="mx-auto max-w-screen-2xl px-4 py-8 sm:px-6 lg:px-8 space-y-10">
                <div class="flex flex-col gap-4">
                    <h1 class="text-3xl font-bold tracking-tight">"Books"</h1>
                    <form class="flex gap-2" on:submit=submit>
                        <input
                            type="search"
                            prop:value=move || value.get()
                            on:input=move |ev| value.set(event_target_value(&ev))
                            placeholder="Search by title or author..."
                            class="flex-1 rounded-lg bg-zinc-800 px-4 py-2.5 text-sm text-white light:text-foreground placeholder-zinc-500 outline-none focus:ring-2 focus:ring-white/20"
                        />
                        <button type="submit" class="rounded-lg bg-white px-4 py-2.5 text-sm font-medium text-black light:bg-zinc-100 light:text-white hover:bg-zinc-200 light:hover:bg-zinc-200">"Search"</button>
                    </form>
                    <Show when=move || !message.get().is_empty()>
                        <p class="rounded-md border border-red-500/30 bg-red-500/10 px-4 py-2 text-sm text-red-300 light:text-red-700">{move || message.get()}</p>
                    </Show>
                </div>

                <Suspense fallback=|| view! { <Loading /> }>
                    {move || hits.get().map(|found| match found {
                        None => ().into_any(),
                        Some(Err(err)) => view! { <LoadError message=load_failed("search results", &err) on_retry=Callback::new(move |_| hits.refetch()) /> }.into_any(),
                        Some(Ok(list)) if list.is_empty() => view! { <p class="text-sm text-muted-foreground">"No books found."</p> }.into_any(),
                        Some(Ok(list)) => view! {
                            <section>
                                <h2 class="mb-4 text-xl font-semibold">"Results"</h2>
                                <div class="grid grid-cols-2 gap-4 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-6">
                                    {list.into_iter().map(|hit| {
                                        let marks = hit.requests.clone();
                                        let button = move |format: &'static str, hit: Hit| {
                                            let mark = marks.iter().find(|m| m.format == format).cloned();
                                            match mark {
                                                Some(mark) => view! {
                                                    <span class=format!("rounded px-2 py-1 text-xs font-medium text-center {}", status_label(&mark.status).1)>
                                                        {format!("{}: {}", format_label(format), status_label(&mark.status).0)}
                                                    </span>
                                                }.into_any(),
                                                None => view! {
                                                    <button
                                                        disabled=move || busy.get()
                                                        on:click=move |_| request(hit.clone(), format)
                                                        class="rounded bg-zinc-800 px-2 py-1 text-xs font-medium text-white light:text-foreground hover:bg-zinc-700 disabled:opacity-50"
                                                    >
                                                        {format!("Get {}", format_label(format).to_lowercase())}
                                                    </button>
                                                }.into_any(),
                                            }
                                        };
                                        view! {
                                            <div class="flex flex-col gap-2">
                                                {match cover(hit.cover_id, "M") {
                                                    Some(src) => view! { <img src=src alt="" loading="lazy" class="aspect-[2/3] w-full rounded-lg bg-zinc-800 object-cover" /> }.into_any(),
                                                    None => view! { <div class="aspect-[2/3] w-full rounded-lg bg-zinc-800"></div> }.into_any(),
                                                }}
                                                <div>
                                                    <p class="text-sm font-medium leading-tight">{hit.title.clone()}</p>
                                                    <p class="text-xs text-muted-foreground">
                                                        {hit.author.clone().unwrap_or_default()}
                                                        {hit.year.map(|y| format!(" · {y}"))}
                                                    </p>
                                                </div>
                                                <div class="flex flex-col gap-1">
                                                    {button("ebook", hit.clone())}
                                                    {button("audiobook", hit)}
                                                </div>
                                            </div>
                                        }
                                    }).collect_view()}
                                </div>
                            </section>
                        }.into_any(),
                    })}
                </Suspense>

                <Suspense fallback=|| ()>
                    {move || books.get().map(|answer| {
                        let all = match answer {
                            Ok(all) => all,
                            Err(err) => return view! { <LoadError message=load_failed("the books", &err) on_retry=Callback::new(move |_| books.refetch()) /> }.into_any(),
                        };
                        let (library, waiting): (Vec<Book>, Vec<Book>) =
                            all.into_iter().partition(|b| b.status == "available");
                        view! {
                            <section>
                                <h2 class="mb-4 text-xl font-semibold">"Requested"</h2>
                                {if waiting.is_empty() {
                                    view! { <p class="text-sm text-zinc-500">"Nothing on its way."</p> }.into_any()
                                } else {
                                    view! {
                                        <ul class="divide-y divide-zinc-800 overflow-hidden rounded-lg border border-zinc-800">
                                            {waiting.into_iter().map(|book| {
                                                let (label, badge) = status_label(&book.status);
                                                let id = book.id;
                                                let pending = book.status == "pending";
                                                view! {
                                                    <li class="flex flex-wrap items-center gap-x-4 gap-y-2 px-4 py-3">
                                                        <BookLine book=book.clone() />
                                                        <span class=format!("rounded px-2 py-1 text-xs font-medium {badge}")>{label}</span>
                                                        {move || (is_admin() && pending).then(|| view! {
                                                            <button disabled=move || busy.get() on:click=move |_| act(api::Method::Post, format!("/api/books/{id}/approve"), None) class="rounded bg-green-600 px-3 py-1 text-xs font-medium text-white hover:bg-green-500 disabled:opacity-50">"Approve"</button>
                                                            <button disabled=move || busy.get() on:click=move |_| act(api::Method::Post, format!("/api/books/{id}/decline"), None) class="rounded bg-zinc-700 px-3 py-1 text-xs font-medium text-white light:text-foreground hover:bg-zinc-600 disabled:opacity-50">"Decline"</button>
                                                        })}
                                                        <button
                                                            disabled=move || busy.get()
                                                            on:click=move |_| act(api::Method::Delete, format!("/api/books/{id}"), Some("Cancel this book request? Anything already downloaded for it is deleted.".to_string()))
                                                            class="rounded bg-zinc-800 px-3 py-1 text-xs font-medium text-red-400 light:text-red-700 hover:bg-zinc-700 disabled:opacity-50"
                                                        >
                                                            "Cancel"
                                                        </button>
                                                    </li>
                                                }
                                            }).collect_view()}
                                        </ul>
                                    }.into_any()
                                }}
                            </section>
                            <section>
                                <h2 class="mb-4 text-xl font-semibold">"In the library"</h2>
                                {if library.is_empty() {
                                    view! { <p class="text-sm text-zinc-500">"No books yet."</p> }.into_any()
                                } else {
                                    view! {
                                        <ul class="divide-y divide-zinc-800 overflow-hidden rounded-lg border border-zinc-800">
                                            {library.into_iter().map(|book| {
                                                let id = book.id;
                                                let folder = book.file_path.clone().unwrap_or_default();
                                                let question = format!("Delete \"{}\" from the server? Its files are removed everywhere and this cannot be undone.", book.title);
                                                view! {
                                                    <li class="flex flex-wrap items-center gap-x-4 gap-y-2 px-4 py-3">
                                                        <BookLine book=book.clone() />
                                                        <span class="hidden truncate text-xs text-zinc-500 md:block md:max-w-xs" title=folder.clone()>{folder.clone()}</span>
                                                        {move || is_admin().then(|| {
                                                            let question = question.clone();
                                                            view! {
                                                                <button
                                                                    disabled=move || busy.get()
                                                                    on:click=move |_| act(api::Method::Delete, format!("/api/books/{id}"), Some(question.clone()))
                                                                    class="rounded bg-red-600/90 px-3 py-1 text-xs font-medium text-white hover:bg-red-500 disabled:opacity-50"
                                                                >
                                                                    "Delete from server"
                                                                </button>
                                                            }
                                                        })}
                                                    </li>
                                                }
                                            }).collect_view()}
                                        </ul>
                                    }.into_any()
                                }}
                            </section>
                        }
                            .into_any()
                    })}
                </Suspense>
            </div>
        </div>
    }
}

#[component]
fn BookLine(book: Book) -> impl IntoView {
    view! {
        {match cover(book.cover_id, "S") {
            Some(src) => view! { <img src=src alt="" loading="lazy" class="h-14 w-10 flex-shrink-0 rounded bg-zinc-800 object-cover" /> }.into_any(),
            None => view! { <div class="h-14 w-10 flex-shrink-0 rounded bg-zinc-800"></div> }.into_any(),
        }}
        <div class="min-w-[12rem] flex-1">
            <p class="truncate text-sm font-medium">{book.title.clone()}</p>
            <p class="truncate text-xs text-muted-foreground">
                {book.author.clone().unwrap_or_else(|| "Unknown author".into())}
                {book.year.map(|y| format!(" · {y}"))}
                {format!(" · {}", format_label(&book.format))}
                {(!book.username.is_empty()).then(|| format!(" · requested by {}", book.username))}
            </p>
        </div>
    }
}
