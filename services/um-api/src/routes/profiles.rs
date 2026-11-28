//! Quality profiles: `/api/quality-profiles`, `/api/quality-profiles/{id}` and
//! `/api/automation/profiles`.
//!
//! Two contract tags, one subject, so one module. A profile is the set of rules a grab is scored
//! against — resolution and format conditions, a language, an audio preference, a cutoff to stop
//! upgrading at. `um-grab` reads them; these routes are the only thing that writes one.
//!
//! ### Profiles have owners, and that is what makes the auth here unusual
//!
//! A profile with `user_id IS NULL` is **shared**: everyone sees it, and it affects everyone's
//! grabs. One with an owner is private to them. The three surfaces divide on that line:
//!
//! * `/api/quality-profiles` is the admin editor. It lists the shared profiles only, alongside the
//!   quality ladder and every custom format, and creates shared ones.
//! * `/api/automation/profiles` is what a signed-in user sees: the shared profiles plus their own,
//!   and their default. Creating here makes a profile owned by the caller.
//! * `/api/quality-profiles/{id}` edits one, and **who may edit depends on the row**.
//!
//! ### The refusal order on `{id}` is not this service's usual one
//!
//! Every other gated route here checks the origin, then the session, then looks at the data. The
//! reference's `authoriseProfileEdit` looks at the data *first*, and the order is load-bearing:
//!
//! 1. `verifyOrigin()` — a cross-origin caller is refused knowing nothing.
//! 2. **The profile is read. No such id is a 404, before any auth check runs at all.**
//! 3. A shared profile needs an admin; a failure is 403 `Admin required for shared profiles`.
//! 4. An owned profile needs a session (401), then ownership or admin (403).
//!
//! So an anonymous caller asking to PATCH a profile that does not exist gets 404, not 401. That
//! reads like an information leak and is the opposite — the ids are small integers, every one of
//! them is already listed to any signed-in user by `/api/automation/profiles`, and there is
//! nothing behind an id to discover. `contracts/openapi.yaml` records this in full under the PATCH
//! description; its `x-auth-level: user` is the floor, not the whole rule.
//!
//! This is also the only place in the reference where the redirect-throwing auth helpers are
//! caught and turned into real status codes, which is why it is the one file whose per-handler
//! auth cannot be read off the handler bodies.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};
use um_auth::extract::{MaybeSession, RequireAdmin, RequireUser};
use um_auth::middleware::now_ms;
use um_auth::session::SessionData;
use um_db::writes::quality::ProfileEdit;

use crate::routes::account::{json_body, mutating_session, Refusal};
use crate::routes::{admin_refusal, error, server_error};
use crate::state::AppState;

/// `20` profile creations an hour, per user — the reference's ceiling.
const CREATE_LIMIT: u32 = 20;
const CREATE_WINDOW_MS: i64 = 60 * 60 * 1000;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/quality-profiles",
            get(list_shared).post(create_shared),
        )
        .route(
            "/api/quality-profiles/{id}",
            get(detail).patch(edit).delete(remove),
        )
        .route(
            "/api/automation/profiles",
            get(list_for_user).post(create_owned),
        )
}

/// The admin editor's payload: the shared profiles, the quality ladder, every custom format.
///
/// No origin check — a read, and the reference guards only its mutating handlers.
async fn list_shared(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
) -> Response {
    let profiles = match um_db::queries::quality::all_profiles_full(&state.pool, None).await {
        Ok(profiles) => profiles,
        Err(err) => return server_error("listing quality profiles", err),
    };
    let tiers = match um_db::queries::quality::tiers(&state.pool).await {
        Ok(tiers) => tiers,
        Err(err) => return server_error("listing quality tiers", err),
    };
    let formats = match um_db::queries::quality::custom_formats(&state.pool).await {
        Ok(formats) => formats,
        Err(err) => return server_error("listing custom formats", err),
    };

    Json(json!({ "profiles": profiles, "tiers": tiers, "formats": formats })).into_response()
}

/// Create a shared profile.
async fn create_shared(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    if let Some(refusal) = admin_refusal(&state, &headers, session) {
        return refusal.into_response();
    }

    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    let Some(name) = trimmed(&body, "name") else {
        return error(StatusCode::BAD_REQUEST, "name is required");
    };

    // Off by default, and deliberately: upgrade-until-cutoff re-grabbing is opt-in for a new
    // profile, which the reference changed in July 2026 — a shared profile affects everyone.
    let upgrade_allowed = body
        .get("upgrade_allowed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let cutoff_quality_id = body.get("cutoff_quality_id").and_then(Value::as_i64);
    let min_format_score = body
        .get("min_format_score")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let cutoff_format_score = body
        .get("cutoff_format_score")
        .and_then(Value::as_i64)
        .unwrap_or(0);

    match um_db::writes::quality::create_shared_profile(
        &state.pool,
        &name,
        upgrade_allowed,
        cutoff_quality_id,
        min_format_score,
        cutoff_format_score,
    )
    .await
    {
        Ok(id) => (StatusCode::CREATED, Json(json!({ "id": id }))).into_response(),
        Err(err) => server_error("creating a quality profile", err),
    }
}

/// Everything the caller may use, plus which one is theirs by default.
async fn list_for_user(
    State(state): State<Arc<AppState>>,
    RequireUser(session): RequireUser,
) -> Response {
    if session.force_pw_change {
        return Refusal::PasswordChange.into_response();
    }

    let profiles =
        match um_db::queries::quality::all_profiles_full(&state.pool, Some(&session.user_id)).await
        {
            Ok(profiles) => profiles,
            Err(err) => return server_error("listing quality profiles", err),
        };
    let default_profile_id =
        match um_db::queries::account::default_quality_profile(&state.pool, &session.user_id).await
        {
            Ok(id) => id,
            Err(err) => return server_error("reading the default quality profile", err),
        };

    Json(json!({ "profiles": profiles, "defaultProfileId": default_profile_id })).into_response()
}

/// Create a profile owned by the caller.
async fn create_owned(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    body: Bytes,
) -> Response {
    let session = match mutating_session(&state, &headers, session) {
        Ok(session) => session,
        Err(refusal) => return refusal.into_response(),
    };

    // A ceiling on how many one user can make. The gate is deliberately `requireAuth` and not
    // `requireAdmin`: these profiles are user-owned by design, and the thing that was missing was
    // a limit rather than a role.
    let decision = state.rate_limiter.check(
        &format!("create-profile:{}", session.user_id),
        CREATE_LIMIT,
        CREATE_WINDOW_MS,
        now_ms(),
    );
    if !decision.allowed {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(
                "retry-after",
                (decision.retry_after_ms / 1000).max(1).to_string(),
            )],
            Json(json!({ "error": "Too many quality profiles created. Try again later." })),
        )
            .into_response();
    }

    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };
    let Some(name) = trimmed(&body, "name") else {
        return error(StatusCode::BAD_REQUEST, "name is required");
    };

    let conditions = well_formed_conditions(body.get("conditions"));

    let id = match um_db::writes::quality::create_user_profile(
        &state.pool,
        &name,
        &conditions,
        &session.user_id,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => return server_error("creating a quality profile", err),
    };

    // The reference answers with the raw row rather than the `getProfileFull` projection, so a
    // freshly created profile comes back with `conditions` as **text** where every other route
    // hands it over parsed. Copied rather than made consistent.
    match um_db::queries::quality::profile_by_id(&state.pool, id).await {
        Ok(Some(profile)) => (StatusCode::CREATED, Json(profile)).into_response(),
        Ok(None) => server_error("re-reading a created profile", "row vanished"),
        Err(err) => server_error("re-reading a created profile", err),
    }
}

/// One profile in full. Admin only, unconditionally — even for a profile the caller owns.
///
/// That is inconsistent with the PATCH and DELETE below, which let the owner through, and the
/// inconsistency is the reference's. A non-admin owner can edit and delete their own profile but
/// cannot fetch it by id here; they still see it in `/api/automation/profiles`, which is how the
/// UI actually loads it, so nothing is unreachable. Ported as-is rather than quietly widened —
/// loosening an admin gate is not the kind of thing to do as a side effect of a port.
async fn detail(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_session): RequireAdmin,
    Path(id): Path<String>,
) -> Response {
    let Some(id) = profile_id(&id) else {
        return not_found();
    };
    match um_db::queries::quality::profile_full(&state.pool, id).await {
        Ok(Some(profile)) => Json(profile).into_response(),
        Ok(None) => not_found(),
        Err(err) => server_error("reading a quality profile", err),
    }
}

/// Update a profile: any subset of its fields, its format scores, or a new custom format.
async fn edit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let id = match authorise_edit(&state, &headers, session, &id).await {
        Ok(id) => id,
        Err(refusal) => return refusal,
    };

    let Some(body) = json_body(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid request");
    };

    let name = body.get("name").and_then(Value::as_str).map(str::trim);
    // `language.trim() || 'any'` — a blank value means no constraint rather than an empty string.
    let language = body.get("language").and_then(Value::as_str).map(|text| {
        if text.trim().is_empty() {
            "any"
        } else {
            text.trim()
        }
    });
    let audio_mode = body.get("audio_mode").and_then(Value::as_str).map(|text| {
        if text.trim().is_empty() {
            "any"
        } else {
            text.trim()
        }
    });
    // `Math.max(0, Math.floor(…))` — a negative delay would make every release instantly eligible.
    let delay_minutes = body
        .get("delay_minutes")
        .and_then(Value::as_f64)
        .map(|minutes| (minutes.floor() as i64).max(0));
    // Present-but-null clears the cutoff; absent leaves it alone.
    let cutoff_quality_id = body
        .get("cutoff_quality_id")
        .map(|value| value.as_i64().filter(|_| !value.is_null()));
    let conditions = body
        .get("conditions")
        .map(|value| well_formed_conditions(Some(value)));

    let edit = ProfileEdit {
        name,
        upgrade_allowed: body.get("upgrade_allowed").and_then(Value::as_bool),
        cutoff_quality_id,
        min_format_score: body.get("min_format_score").and_then(Value::as_i64),
        cutoff_format_score: body.get("cutoff_format_score").and_then(Value::as_i64),
        language,
        audio_mode,
        delay_minutes,
        conditions: conditions.as_deref(),
    };

    if edit.touches_anything() {
        if let Err(err) = um_db::writes::quality::update_profile(&state.pool, id, &edit).await {
            return server_error("updating a quality profile", err);
        }
    }

    // A new custom format is created (or reused by name) and attached at score zero.
    if let Some(new_format) = body.get("new_format") {
        let name = new_format.get("name").and_then(Value::as_str);
        if let Some(name) = name.map(str::trim).filter(|text| !text.is_empty()) {
            let specs = new_format
                .get("specs")
                .map(ToString::to_string)
                .unwrap_or_else(|| "[]".to_string());
            if let Err(err) =
                um_db::writes::quality::attach_new_format(&state.pool, id, name, &specs).await
            {
                return server_error("attaching a custom format", err);
            }
        }
    }

    // `formats` replaces every attachment on the profile, rather than merging into them.
    if let Some(Value::Array(formats)) = body.get("formats") {
        let pairs: Vec<(i64, i64)> = formats
            .iter()
            .filter_map(|entry| {
                Some((
                    entry.get("format_id").and_then(Value::as_i64)?,
                    entry.get("score").and_then(Value::as_i64).unwrap_or(0),
                ))
            })
            .collect();
        if let Err(err) =
            um_db::writes::quality::replace_profile_formats(&state.pool, id, &pairs).await
        {
            return server_error("replacing profile formats", err);
        }
    }

    match um_db::queries::quality::profile_full(&state.pool, id).await {
        Ok(Some(profile)) => Json(profile).into_response(),
        Ok(None) => not_found(),
        Err(err) => server_error("reading a quality profile", err),
    }
}

/// Delete a profile and its format attachments.
async fn remove(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    session: MaybeSession,
    Path(id): Path<String>,
) -> Response {
    let id = match authorise_edit(&state, &headers, session, &id).await {
        Ok(id) => id,
        Err(refusal) => return refusal,
    };

    match um_db::writes::quality::delete_profile(&state.pool, id).await {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => server_error("deleting a quality profile", err),
    }
}

/// The `{id}` gate, in the reference's order: origin, then the row, then who the caller is.
///
/// Returns the profile id when the caller may proceed. See the module note for why the 404 comes
/// before any auth check — it is the reference's order and the ids carry nothing worth hiding.
// The refusal IS the response this returns, built once on a cold path; boxing it would only add
// an allocation and an unwrap at both call sites.
#[allow(clippy::result_large_err)]
async fn authorise_edit(
    state: &AppState,
    headers: &HeaderMap,
    session: MaybeSession,
    raw_id: &str,
) -> Result<i64, Response> {
    if !state.auth.origins.permits(headers) {
        return Err(Refusal::CrossOrigin.into_response());
    }

    let Some(id) = profile_id(raw_id) else {
        return Err(not_found());
    };
    let owner = match um_db::queries::quality::profile_owner(&state.pool, id).await {
        Ok(Some(owner)) => owner,
        Ok(None) => return Err(not_found()),
        Err(err) => return Err(server_error("reading a quality profile", err)),
    };

    let session: Option<SessionData> = session.0;
    match owner {
        // Shared: admin only, and the message says so rather than being the generic refusal.
        None => match session {
            Some(session) if session.is_admin() => Ok(id),
            Some(_) | None => Err(error(
                StatusCode::FORBIDDEN,
                "Admin required for shared profiles",
            )),
        },
        // Owned: a session first, then the owner or an admin.
        Some(owner) => match session {
            None => Err(error(StatusCode::UNAUTHORIZED, "Unauthorised")),
            Some(session) if session.user_id == owner || session.is_admin() => Ok(id),
            Some(_) => Err(error(StatusCode::FORBIDDEN, "Forbidden")),
        },
    }
}

/// `{ "error": "Not found" }`, the body this group's 404s use.
fn not_found() -> Response {
    error(StatusCode::NOT_FOUND, "Not found")
}

/// `parseInt(id, 10)`, refusing what the reference refuses.
///
/// A non-numeric id becomes `NaN`, which matches no row, so it lands on the same 404 a missing
/// profile gets rather than a 400 — the reference has no `isNaN` guard on this route.
fn profile_id(raw: &str) -> Option<i64> {
    let parsed = crate::routes::params::js_parse_int(raw);
    parsed.is_finite().then_some(parsed as i64)
}

/// A required, non-blank string field, trimmed.
fn trimmed(body: &Value, key: &str) -> Option<String> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Conditions as JSON text, keeping only entries shaped like a condition.
///
/// The reference filters on `typeof c.type === 'string' && typeof c.value === 'string'` and drops
/// anything else, so a malformed entry is discarded rather than failing the request. A value that
/// is not an array at all becomes an empty one.
fn well_formed_conditions(value: Option<&Value>) -> String {
    let Some(Value::Array(entries)) = value else {
        return "[]".to_string();
    };
    let kept: Vec<&Value> = entries
        .iter()
        .filter(|entry| {
            entry.get("type").and_then(Value::as_str).is_some()
                && entry.get("value").and_then(Value::as_str).is_some()
        })
        .collect();
    serde_json::to_string(&kept).unwrap_or_else(|_| "[]".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditions_keep_only_well_formed_entries() {
        let body = json!([
            { "type": "resolution", "value": "1080p", "required": true },
            { "type": "resolution" },
            { "value": "x265" },
            "nonsense",
        ]);
        let kept = well_formed_conditions(Some(&body));
        assert!(kept.contains("1080p"));
        assert_eq!(kept.matches("\"type\"").count(), 1);
    }

    #[test]
    fn conditions_that_are_not_an_array_become_an_empty_one() {
        assert_eq!(well_formed_conditions(None), "[]");
        assert_eq!(well_formed_conditions(Some(&json!("nope"))), "[]");
        assert_eq!(well_formed_conditions(Some(&json!({}))), "[]");
    }

    #[test]
    fn an_id_that_is_not_a_number_matches_no_row() {
        assert_eq!(profile_id("3"), Some(3));
        assert_eq!(profile_id("3abc"), Some(3));
        assert_eq!(profile_id("abc"), None);
    }
}
