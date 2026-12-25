//! TMDB results as poster cards, marked "In Library" or with request options: the reference's
//! `DiscoverResults`, which the search and browse pages share.

use std::collections::HashMap;

use leptos::prelude::*;
use serde::{Deserialize, Serialize};

use crate::api;
use crate::auth::Auth;
use crate::models::Request;
use crate::request::RequestOptions;

/// One TMDB search or discover result, as um-api sends it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TmdbResult {
    pub tmdb_id: i64,
    pub media_type: String,
    pub title: String,
    pub year: Option<i64>,
    pub overview: String,
    pub poster_path: Option<String>,
    pub rating: Option<f64>,
}

/// A result with what the viewer already has of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoverItem {
    pub result: TmdbResult,
    pub library_id: Option<String>,
    pub request_status: Option<String>,
    pub request_type: Option<String>,
}

/// The viewer's own requests out of what `/api/requests` answers. It gives an admin everyone's,
/// and a title someone else asked for is not one the admin asked for.
fn own(requests: Vec<Request>, user_id: &str) -> Vec<Request> {
    requests
        .into_iter()
        .filter(|r| r.user_id == user_id)
        .collect()
}

/// The viewer's own requests, or none when signed out.
pub async fn own_requests(auth: Auth) -> Vec<Request> {
    let Some(user) = auth.user.await else {
        return Vec::new();
    };
    let all = api::get("/api/requests").await.unwrap_or_default();
    own(all, &user.user_id)
}

/// How `/api/media/by-tmdb` names a title: TMDB numbers movies and shows separately, so the number
/// alone can mean one of each.
fn library_key(r: &TmdbResult) -> String {
    format!("{}:{}", r.media_type, r.tmdb_id)
}

/// Mark results with their library row and the viewer's request, as the reference's pages did
/// before rendering them. Anonymous viewers have no requests; that is not an error.
pub async fn annotate(results: Vec<TmdbResult>, auth: Auth) -> Vec<DiscoverItem> {
    let ids: Vec<String> = results.iter().map(library_key).collect();
    let library: HashMap<String, String> = if ids.is_empty() {
        HashMap::new()
    } else {
        api::get(format!("/api/media/by-tmdb?ids={}", ids.join(",")))
            .await
            .unwrap_or_default()
    };
    let requests = own_requests(auth).await;
    let mut by_key: HashMap<String, (String, Option<String>)> = HashMap::new();
    for r in requests.into_iter().filter(|r| r.status != "expired") {
        by_key.insert(
            format!("{}-{}", r.media_type, r.tmdb_id),
            (r.status, r.request_type),
        );
    }
    results
        .into_iter()
        .map(|result| {
            let req = by_key
                .get(&format!("{}-{}", result.media_type, result.tmdb_id))
                .cloned();
            DiscoverItem {
                library_id: library.get(&library_key(&result)).cloned(),
                request_status: req.as_ref().map(|r| r.0.clone()),
                request_type: req.and_then(|r| r.1),
                result,
            }
        })
        .collect()
}

#[component]
pub fn DiscoverResults(
    items: Vec<DiscoverItem>,
    #[prop(optional, into)] query: String,
) -> impl IntoView {
    if items.is_empty() {
        let text = if query.is_empty() {
            "No results.".to_owned()
        } else {
            format!("No results for \"{query}\"")
        };
        return view! { <div class="flex h-40 items-center justify-center text-zinc-500">{text}</div> }.into_any();
    }
    view! {
        <div class="grid grid-cols-2 gap-4 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 xl:grid-cols-6">
            {items.into_iter().map(|item| {
                let r = item.result;
                let detail = format!("/browse/discover/{}/{}", r.media_type, r.tmdb_id);
                let poster = r.poster_path.clone().filter(|p| !p.is_empty()).map(|p| format!("https://image.tmdb.org/t/p/w185{p}"));
                let in_library = item.library_id.is_some();
                view! {
                    <div class="group flex flex-col overflow-hidden rounded-lg bg-zinc-900 ring-1 ring-white/5 transition hover:ring-white/20 hover:-translate-y-0.5">
                        <a href=detail.clone() class="relative aspect-[2/3] w-full bg-zinc-800 block">
                            {match poster {
                                Some(src) => view! { <img src=src alt=r.title.clone() loading="lazy" class="absolute inset-0 h-full w-full object-cover" /> }.into_any(),
                                None => view! {
                                    <div class="flex h-full w-full items-center justify-center text-zinc-600">
                                        <svg xmlns="http://www.w3.org/2000/svg" class="h-10 w-10" fill="none" viewBox="0 0 24 24" stroke="currentColor" stroke-width="1">
                                            <path stroke-linecap="round" stroke-linejoin="round" d="M15.75 10.5l4.72-4.72a.75.75 0 011.28.53v11.38a.75.75 0 01-1.28.53l-4.72-4.72M4.5 18.75h9a2.25 2.25 0 002.25-2.25v-9a2.25 2.25 0 00-2.25-2.25h-9A2.25 2.25 0 002.25 7.5v9a2.25 2.25 0 002.25 2.25z" />
                                        </svg>
                                    </div>
                                }
                                    .into_any(),
                            }}
                            <span class="absolute left-1.5 top-1.5 rounded bg-black/70 px-1.5 py-0.5 text-[10px] font-semibold uppercase tracking-wide text-white/80">
                                {if r.media_type == "movie" { "Movie" } else { "TV" }}
                            </span>
                            {r.rating.filter(|x| *x > 0.0).map(|rating| view! {
                                <span class="absolute right-1.5 top-1.5 flex items-center gap-0.5 rounded bg-black/70 px-1.5 py-0.5 text-[10px] font-medium text-yellow-400">
                                    <svg class="h-2.5 w-2.5 fill-current" viewBox="0 0 20 20">
                                        <path d="M9.049 2.927c.3-.921 1.603-.921 1.902 0l1.07 3.292a1 1 0 00.95.69h3.462c.969 0 1.371 1.24.588 1.81l-2.8 2.034a1 1 0 00-.364 1.118l1.07 3.292c.3.921-.755 1.688-1.54 1.118l-2.8-2.034a1 1 0 00-1.175 0l-2.8 2.034c-.784.57-1.838-.197-1.539-1.118l1.07-3.292a1 1 0 00-.364-1.118L2.98 8.72c-.783-.57-.38-1.81.588-1.81h3.461a1 1 0 00.951-.69l1.07-3.292z" />
                                    </svg>
                                    {format!("{rating:.1}")}
                                </span>
                            })}
                            {in_library.then(|| view! {
                                <div class="absolute inset-0 flex items-center justify-center bg-black/50 opacity-0 transition-opacity group-hover:opacity-100">
                                    <span class="rounded-full bg-green-600 px-3 py-1 text-xs font-semibold text-white">"In Library"</span>
                                </div>
                            })}
                        </a>
                        <div class="flex flex-1 flex-col p-2.5">
                            <a href=detail class="line-clamp-2 text-sm font-medium leading-tight text-white light:text-foreground hover:text-zinc-300">
                                {r.title.clone()}
                                {r.year.map(|y| view! { <span class="ml-1 font-normal text-zinc-400">{format!("({y})")}</span> })}
                            </a>
                            <div class="mt-auto pt-2">
                                {match item.library_id {
                                    Some(id) => view! {
                                        <a href=format!("/browse/{id}") class="inline-flex items-center rounded px-2.5 py-1.5 text-xs font-medium bg-green-900/60 light:bg-green-100 text-green-300 light:text-green-800 hover:bg-green-900/80 light:hover:bg-green-200 transition-colors">"Watch"</a>
                                    }
                                        .into_any(),
                                    None => {
                                        let mut opts = view! {
                                            <RequestOptions
                                                tmdb_id=r.tmdb_id
                                                media_type=r.media_type.clone()
                                                title=r.title.clone()
                                                year=r.year
                                                poster_path=r.poster_path.clone()
                                                overview=Some(r.overview.clone())
                                                compact=true
                                            />
                                        }
                                            .into_any();
                                        if let Some(status) = item.request_status {
                                            opts = view! {
                                                <RequestOptions
                                                    tmdb_id=r.tmdb_id
                                                    media_type=r.media_type.clone()
                                                    title=r.title.clone()
                                                    year=r.year
                                                    poster_path=r.poster_path.clone()
                                                    overview=Some(r.overview.clone())
                                                    existing_status=status
                                                    existing_type=item.request_type.unwrap_or_default()
                                                    compact=true
                                                />
                                            }
                                                .into_any();
                                        }
                                        opts
                                    }
                                }}
                            </div>
                        </div>
                    </div>
                }
            }).collect_view()}
        </div>
    }
        .into_any()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_admin_is_not_shown_other_peoples_requests_as_their_own() {
        let request = |id, user: &str| Request {
            id,
            user_id: user.to_owned(),
            ..Request::default()
        };
        let mine = own(vec![request(1, "ann"), request(2, "bob")], "bob");
        assert_eq!(mine.iter().map(|r| r.id).collect::<Vec<_>>(), [2]);
    }
}
