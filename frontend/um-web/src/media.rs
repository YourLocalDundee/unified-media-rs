//! Shared media pieces: the reference's `MediaCard`, and the poster choice its pages repeat.

use leptos::prelude::*;

use crate::models::MediaItem;
use crate::ui::tmdb_image;

/// The reference's `resolveCardImage`: the item's poster, else its show's, else either backdrop.
pub fn card_image(
    item: &MediaItem,
    series: Option<(&Option<String>, &Option<String>)>,
) -> Option<String> {
    let (s_poster, s_backdrop) = series.unwrap_or((&None, &None));
    tmdb_image(item.poster_path.as_deref(), "w342")
        .or_else(|| tmdb_image(s_poster.as_deref(), "w342"))
        .or_else(|| tmdb_image(s_backdrop.as_deref(), "w780"))
        .or_else(|| tmdb_image(item.backdrop_path.as_deref(), "w780"))
}

/// A poster card with its title and year under it.
#[component]
pub fn MediaCard(
    #[prop(into)] title: String,
    #[prop(into)] href: String,
    #[prop(default = None)] year: Option<i64>,
    #[prop(default = None)] image: Option<String>,
    /// `Movie`, `Series`, `Episode`; shown as a badge, and `Episode` makes the card wide.
    #[prop(optional, into)]
    kind: String,
    #[prop(optional)] wide: bool,
    #[prop(default = true)] show_type_badge: bool,
    #[prop(default = true)] show_year: bool,
    #[prop(optional)] fill_width: bool,
    /// Shown inside the image's bottom edge, 0..1.
    #[prop(optional)]
    progress: Option<f64>,
) -> impl IntoView {
    let broken = RwSignal::new(false);
    let wide = wide || kind == "Episode";
    let width = if fill_width {
        "w-full min-w-0"
    } else if wide {
        "w-[213px] sm:w-[284px] tv:w-[17rem]"
    } else {
        "w-[120px] sm:w-[160px] tv:w-[9.75rem]"
    };
    let aspect = if wide { "aspect-video" } else { "aspect-[2/3]" };
    let badge = (show_type_badge && !kind.is_empty()).then(|| {
        if kind == "Series" {
            "TV".to_owned()
        } else {
            kind.clone()
        }
    });
    let title_img = title.clone();
    let title_alt = title.clone();
    view! {
        <a href=href class=format!("group block flex-shrink-0 {width}")>
            <div class=format!(
                "relative w-full {aspect} overflow-hidden bg-zinc-800 rounded-lg transition-transform duration-200 group-hover:scale-105 group-hover:ring-2 group-hover:ring-white/20",
            )>
                {move || match image.clone().filter(|_| !broken.get()) {
                    Some(src) => view! {
                        <img
                            src=src
                            alt=title_alt.clone()
                            loading="lazy"
                            class="absolute inset-0 h-full w-full object-cover"
                            on:error=move |_| broken.set(true)
                        />
                    }
                        .into_any(),
                    None => view! {
                        <div class="flex h-full w-full items-center justify-center bg-zinc-900 rounded-lg">
                            <p class="text-zinc-500 text-xs px-2 text-center leading-tight line-clamp-3">{title_img.clone()}</p>
                        </div>
                    }
                        .into_any(),
                }}
                {badge.map(|b| view! {
                    <span class="absolute top-1.5 left-1.5 rounded bg-black/60 px-1.5 py-0.5 text-[10px] font-medium text-white/80 uppercase tracking-wide">{b}</span>
                })}
                {progress.filter(|p| *p > 0.0).map(|p| view! {
                    <div class="absolute bottom-0 left-0 right-0 h-1 bg-zinc-700">
                        <div class="h-full bg-primary" style=format!("width: {}%", (p * 100.0).round().min(100.0))></div>
                    </div>
                })}
            </div>
            <div class="mt-1.5 px-0.5">
                <p class="text-sm font-medium text-foreground truncate leading-tight">{title}</p>
                {year.filter(|_| show_year).map(|y| view! { <p class="text-xs text-muted-foreground mt-0.5">{y}</p> })}
            </div>
        </a>
    }
}
