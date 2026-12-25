//! What deleting a request may take from the download client and the disk, and above all what it
//! must leave. The client is a local fake that lists a few torrents and records every delete.

mod common;

use std::sync::Arc;

use serde_json::{json, Value};
use sqlx::SqlitePool;
use um_clients::download::UmtClient;
use um_db::testing::TestDb;
use um_storage::MediaRoots;
use wiremock::matchers::path;
use wiremock::{Mock, MockServer, ResponseTemplate};

use common::*;

const ROOTS: &str = "/media/movies:/media/tv";

fn listed(hash: &str, save_path: &str) -> Value {
    json!({ "hash": hash, "name": "A.Film", "state": "uploading", "progress": 1.0,
            "save_path": save_path, "content_path": format!("{save_path}/A.Film") })
}

async fn client_listing(info: ResponseTemplate) -> MockServer {
    let client = MockServer::start().await;
    let answers = [
        (
            "/api/v2/auth/login",
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "SID=x; path=/")
                .set_body_string("Ok."),
        ),
        ("/api/v2/torrents/info", info),
        ("/api/v2/torrents/delete", ResponseTemplate::new(200)),
    ];
    for (at, answer) in answers {
        Mock::given(path(at))
            .respond_with(answer)
            .mount(&client)
            .await;
    }
    client
}

/// One film of alice's (request 1, title 200) that grabbed `hashes`.
async fn seed(pool: &SqlitePool, hashes: &[&str]) {
    seed_admin_and_user(pool).await;
    insert_request(pool, 1, 200).await;
    insert_item(pool, 1, 200).await;
    for hash in hashes {
        insert_grab(pool, 1, hash).await;
    }
}

async fn insert_request(pool: &SqlitePool, id: i64, tmdb_id: i64) {
    sqlx::query(
        "INSERT INTO media_requests (id, user_id, tmdb_id, media_type, title, status, created_at,
                                     updated_at)
         VALUES (?, 'u1', ?, 'movie', 'A Film', 'approved', 0, 0)",
    )
    .bind(id)
    .bind(tmdb_id)
    .execute(pool)
    .await
    .expect("request");
}

async fn insert_item(pool: &SqlitePool, id: i64, tmdb_id: i64) {
    sqlx::query(
        "INSERT INTO monitored_items (id, type, title, tmdb_id, quality_profile_id, root_path,
                                      status, scope_type, scope_key, created_at, updated_at)
         VALUES (?, 'movie', 'A Film', ?, 1, '', 'grabbed', 'movie', 'movie', 0, 0)",
    )
    .bind(id)
    .bind(tmdb_id)
    .execute(pool)
    .await
    .expect("item");
}

async fn insert_grab(pool: &SqlitePool, item_id: i64, hash: &str) {
    sqlx::query(
        "INSERT INTO grab_history (item_id, indexer, release_title, info_hash, grabbed_at)
         VALUES (?, 'x', 'A.Film', ?, 0)",
    )
    .bind(item_id)
    .bind(hash)
    .execute(pool)
    .await
    .expect("grab");
}

/// Delete request 1 and return the client's deletes, as `(hashes, files too)`.
async fn delete_request(db: &TestDb, client: &MockServer, roots: &str) -> Vec<(String, bool)> {
    let app = app_with_state(db.pool().clone(), |state| {
        state
            .with_media_roots(MediaRoots::parse(roots))
            .with_downloads(Some(Arc::new(UmtClient::new(
                client.uri(),
                Some("user".to_owned()),
                Some("pass".to_owned()),
                reqwest::Client::new(),
            ))))
    });
    let response = raw(&app, admin_request("DELETE", "/api/requests/1", None)).await;
    assert_eq!(response.status(), 204);
    let requests = client.received_requests().await.expect("requests");
    let mut deletes: Vec<_> = requests
        .iter()
        .filter(|request| request.url.path() == "/api/v2/torrents/delete")
        .map(|request| {
            let body = String::from_utf8_lossy(&request.body);
            let form: std::collections::HashMap<String, String> =
                reqwest::Url::parse(&format!("http://client/?{body}"))
                    .expect("form")
                    .query_pairs()
                    .into_owned()
                    .collect();
            (form["hashes"].clone(), form["deleteFiles"] == "true")
        })
        .collect();
    deletes.sort();
    deletes
}

fn listing(torrents: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(torrents)
}

#[tokio::test]
async fn a_torrent_in_the_library_keeps_its_files_and_one_that_never_got_there_does_not() {
    let db = TestDb::new().await.expect("db");
    // "linked" was imported in place, from a folder outside the configured ones. "gone" is not in
    // the client's list, so nothing says where its files are.
    seed(&db, &["AAAA", "bbbb", "linked", "gone"]).await;
    sqlx::query(
        "INSERT INTO media_items (id, type, title, tmdb_id, file_path, added_at, updated_at)
         VALUES ('m', 'movie', 'A Film', 200, '/elsewhere/A.Film/film.mkv', 0, 0)",
    )
    .execute(db.pool())
    .await
    .expect("library");
    let client = client_listing(listing(json!([
        listed("aaaa", "/media/movies/A Film (1999)"),
        listed("bbbb", "/downloads"),
        listed("linked", "/elsewhere"),
    ])))
    .await;

    let deletes = delete_request(&db, &client, ROOTS).await;
    let with_files: Vec<_> = deletes.iter().filter(|(_, files)| *files).collect();
    assert_eq!(with_files, [&("bbbb".to_owned(), true)], "{deletes:?}");
    let kept = &deletes.iter().find(|(_, files)| !files).expect("kept").0;
    for hash in ["AAAA", "linked", "gone"] {
        assert!(kept.contains(hash), "{deletes:?}");
    }
}

#[tokio::test]
async fn with_no_media_roots_no_files_are_deleted() {
    for roots in ["", " : "] {
        let db = TestDb::new().await.expect("db");
        seed(&db, &["aaaa"]).await;
        let client = client_listing(listing(json!([listed("aaaa", "/media/movies/A Film")]))).await;
        assert_eq!(
            delete_request(&db, &client, roots).await,
            [("aaaa".to_owned(), false)]
        );
    }
}

#[tokio::test]
async fn a_client_that_cannot_list_its_torrents_deletes_no_files() {
    let db = TestDb::new().await.expect("db");
    seed(&db, &["aaaa"]).await;
    let client = client_listing(ResponseTemplate::new(500)).await;
    assert_eq!(
        delete_request(&db, &client, ROOTS).await,
        [("aaaa".to_owned(), false)]
    );
}

#[tokio::test]
async fn a_torrent_another_title_holds_is_left_alone() {
    let db = TestDb::new().await.expect("db");
    seed(&db, &["aaaa", "bbbb"]).await;
    // Another film came in the same pack, its hash written in the other case.
    insert_item(&db, 2, 300).await;
    insert_grab(&db, 2, "AAAA").await;
    let client = client_listing(listing(json!([
        listed("aaaa", "/downloads"),
        listed("bbbb", "/downloads"),
    ])))
    .await;
    assert_eq!(
        delete_request(&db, &client, ROOTS).await,
        [("bbbb".to_owned(), true)]
    );
}

#[tokio::test]
async fn a_torrent_another_request_for_the_title_needs_is_left_alone() {
    let db = TestDb::new().await.expect("db");
    seed(&db, &["aaaa"]).await;
    insert_user(&db, "u2", "bob", 0).await;
    sqlx::query(
        "INSERT INTO media_requests (id, user_id, tmdb_id, media_type, title, status, created_at,
                                     updated_at)
         VALUES (2, 'u2', 200, 'movie', 'A Film', 'approved', 0, 0)",
    )
    .execute(db.pool())
    .await
    .expect("request");
    let client = client_listing(listing(json!([listed("aaaa", "/downloads")]))).await;
    assert_eq!(delete_request(&db, &client, ROOTS).await, []);
}
