//! Read-only smoke test against the real TMDB API.
//!
//! Ignored by default and never run in CI: it needs a real access token and TMDB's servers. Run it
//! by hand when the client is touched — a mock cannot catch a renamed field or an endpoint that
//! started requiring a parameter.
//!
//! ```bash
//! TMDB_ACCESS_TOKEN=… cargo test -p um-clients --test tmdb_live -- --ignored --nocapture
//! ```

use um_clients::tmdb::{MediaKind, TmdbClient};

/// One Piece. Long enough to have a real type-5 arc grouping, which is the whole reason arcs exist.
const ONE_PIECE: i64 = 37854;
const THE_MATRIX: i64 = 603;

#[tokio::test]
#[ignore = "needs a real TMDB token; run with --ignored"]
async fn it_talks_to_real_tmdb() {
    let client = TmdbClient::from_env(reqwest::Client::new()).expect("set TMDB_ACCESS_TOKEN");

    let movie = client
        .search_movie("the matrix", Some(1999))
        .await
        .expect("a search hit");
    println!("search movie: {} ({})", movie.title, movie.release_date);
    assert_eq!(movie.id, THE_MATRIX);

    let detail = client.movie(THE_MATRIX).await.expect("movie detail");
    println!(
        "movie detail: runtime {:?}, imdb {:?}, genres {}",
        detail.runtime,
        detail.imdb_id,
        detail.genres.as_ref().map_or(0, Vec::len)
    );
    // The fields that only exist on the detail endpoint are the reason the two shapes are split.
    assert!(detail.runtime.is_some(), "detail must carry a runtime");
    assert!(detail.imdb_id.is_some(), "detail must carry an imdb id");

    let show = client.tv(ONE_PIECE).await.expect("tv detail");
    let ids = show.external_ids.expect("append_to_response=external_ids");
    println!(
        "tv detail: {} imdb {:?} tvdb {:?}",
        show.name, ids.imdb_id, ids.tvdb_id
    );

    let episodes = client
        .season_episodes(ONE_PIECE, 1)
        .await
        .expect("season 1");
    println!("season 1: {} episodes", episodes.len());
    assert!(!episodes.is_empty());
    assert!(
        episodes.iter().all(|e| e.episode_number > 0),
        "specials are dropped"
    );

    let arcs = client.arcs(ONE_PIECE).await;
    println!("arcs: {}", arcs.len());
    for arc in arcs.iter().take(3) {
        println!(
            "  {:>2} {} ({} episodes)",
            arc.order, arc.name, arc.episode_count
        );
    }
    assert!(!arcs.is_empty(), "One Piece has an official arc grouping");
    assert!(
        arcs.windows(2).all(|pair| pair[0].order <= pair[1].order),
        "arcs come back in story order"
    );

    let titles = client.alternative_titles(ONE_PIECE, MediaKind::Tv).await;
    println!("alternative titles: {}", titles.len());
    assert!(titles.len() <= 20, "capped at 20");
}
