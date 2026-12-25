//! Books end to end: `/api/books` and `/api/books/{id}`.
//!
//! The search itself calls Open Library and is not exercised here; everything after it is.

mod common;

use serde_json::json;
use um_db::testing::TestDb;

use common::*;

fn book(format: &str) -> String {
    json!({
        "workKey": "OL45883W",
        "title": "The Hobbit",
        "author": "J.R.R. Tolkien",
        "year": 1937,
        "coverId": 6979861,
        "format": format,
    })
    .to_string()
}

#[tokio::test]
async fn an_admins_request_is_approved_and_a_users_waits() {
    let db = TestDb::new().await.expect("db");
    seed_admin_and_user(&db).await;
    let app = app(db.pool().clone());

    let (status, body) = send(
        &app,
        admin_request("POST", "/api/books", Some(&book("ebook"))),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["status"], "approved");
    assert_eq!(body["format"], "ebook");

    let (status, body) = send(
        &app,
        request(
            "POST",
            "/api/books",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&book("audiobook")),
        ),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["status"], "pending");

    // The same book in the same format is one request, whoever asks.
    let (status, _) = send(
        &app,
        request(
            "POST",
            "/api/books",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&book("ebook")),
        ),
    )
    .await;
    assert_eq!(status, 409);

    // A user sees their own; an admin sees everyone's.
    let (_, mine) = send(
        &app,
        request("GET", "/api/books", Some("s-alice"), None, None),
    )
    .await;
    assert_eq!(mine.as_array().expect("array").len(), 1);
    let (_, all) = send(&app, admin_request("GET", "/api/books", None)).await;
    assert_eq!(all.as_array().expect("array").len(), 2);
}

#[tokio::test]
async fn only_an_admin_approves_and_only_a_waiting_request() {
    let db = TestDb::new().await.expect("db");
    seed_admin_and_user(&db).await;
    let app = app(db.pool().clone());
    let (_, created) = send(
        &app,
        request(
            "POST",
            "/api/books",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&book("ebook")),
        ),
    )
    .await;
    let id = created["id"].as_i64().expect("id");

    let (status, _) = send(
        &app,
        request(
            "POST",
            &format!("/api/books/{id}/approve"),
            Some("s-alice"),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(status, 403);

    let (status, body) = send(
        &app,
        admin_request("POST", &format!("/api/books/{id}/approve"), None),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "approved");

    let (status, _) = send(
        &app,
        admin_request("POST", &format!("/api/books/{id}/decline"), None),
    )
    .await;
    assert_eq!(status, 409, "an approved request is no longer waiting");
}

#[tokio::test]
async fn a_bad_format_is_refused() {
    let db = TestDb::new().await.expect("db");
    seed_admin_and_user(&db).await;
    let app = app(db.pool().clone());
    let (status, _) = send(
        &app,
        admin_request("POST", "/api/books", Some(&book("film"))),
    )
    .await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn deleting_a_book_in_the_library_removes_its_folder_and_is_an_admins_call() {
    let db = TestDb::new().await.expect("db");
    seed_admin_and_user(&db).await;
    let disk = tempfile::tempdir().expect("tempdir");
    let root = disk.path().join("books");
    let folder = root.join("J.R.R. Tolkien/The Hobbit (1937)");
    std::fs::create_dir_all(&folder).expect("mkdir");
    std::fs::write(folder.join("The Hobbit.epub"), b"book").expect("write");
    // Only this test in this binary reads BOOKS_ROOT.
    std::env::set_var("BOOKS_ROOT", &root);

    let app = app(db.pool().clone());
    let (_, created) = send(
        &app,
        request(
            "POST",
            "/api/books",
            Some("s-alice"),
            Some(ORIGIN),
            Some(&book("ebook")),
        ),
    )
    .await;
    let id = created["id"].as_i64().expect("id");
    sqlx::query("UPDATE book_requests SET status = 'available', file_path = ? WHERE id = ?")
        .bind(folder.to_string_lossy().into_owned())
        .bind(id)
        .execute(db.pool())
        .await
        .expect("mark available");

    let (status, _) = send(
        &app,
        request(
            "DELETE",
            &format!("/api/books/{id}"),
            Some("s-alice"),
            Some(ORIGIN),
            None,
        ),
    )
    .await;
    assert_eq!(status, 403, "a book in the library is deleted by an admin");
    assert!(folder.exists());

    let (status, body) = send(
        &app,
        admin_request("DELETE", &format!("/api/books/{id}"), None),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(!folder.exists());
    assert!(
        !root.join("J.R.R. Tolkien").exists(),
        "the emptied author folder goes too"
    );
    assert!(root.exists());
    let (_, all) = send(&app, admin_request("GET", "/api/books", None)).await;
    assert!(all.as_array().expect("array").is_empty());
}

/// Open Library can list one book as two works; both then hold the same folder.
#[tokio::test]
async fn deleting_a_book_leaves_what_another_request_also_holds() {
    let db = TestDb::new().await.expect("db");
    seed_admin_and_user(&db).await;
    for (id, folder) in [(1, "/b/A/T"), (2, "/b/A/T"), (3, "/b/A/U")] {
        sqlx::query(
            "INSERT INTO book_requests (id, user_id, work_key, title, format, status, info_hash,
                                        file_path, created_at, updated_at)
             VALUES (?1, 'u1', 'OL' || ?1, 'T', 'ebook', 'available', 'h' || (?1 / 2), ?2, 0, 0)",
        )
        .bind(id)
        .bind(folder)
        .execute(db.pool())
        .await
        .expect("book");
    }
    let mut shared = Vec::new();
    for id in 1..=3 {
        let book = um_db::queries::books::get(&db, id)
            .await
            .expect("read")
            .expect("book");
        shared.push(
            um_db::queries::books::shared_with_others(&db, &book)
                .await
                .expect("shared"),
        );
    }
    // Hashes h0, h1, h1.
    assert_eq!(shared, [(false, true), (true, true), (true, false)]);

    // Neither the shared folder nor the shared torrent is touched, so there is nothing to report,
    // though no download client is set and the folder is outside the Books folder.
    let app = app(db.pool().clone());
    let (status, body) = send(&app, admin_request("DELETE", "/api/books/2", None)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["errors"], serde_json::json!([]));
}
