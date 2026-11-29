//! Protected manual READ on the current account. No caller-supplied identity,
//! alias payload, history, cache fallback or WRITE permission.
use super::*;
use axum::{extract::FromRequestParts, http::{request::Parts, Uri}, routing::MethodRouter};
use crate::{api::auth::AdminSessionCheck, platform::db::Database};
use serde::de::{value::MapAccessDeserializer, MapAccess, Visitor};

const INVALID: &str = "app_account_session_alias_request_invalid";
const AUTH: &str = "app_account_session_alias_auth_required";

pub(super) fn route() -> MethodRouter<AppState> {
    post(read_count).layer(DefaultBodyLimit::max(256))
}

struct WebSession { db: Arc<Database>, check: AdminSessionCheck }
impl WebSession { fn current(&self) -> bool { self.check.current(&self.db) } }
impl FromRequestParts<AppState> for WebSession {
    type Rejection = Response;
    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let check = AdminSessionCheck::capture(&state.database, &parts.headers).ok_or_else(|| failure(AUTH))?;
        Ok(Self { db: state.database.clone(), check })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadFields { expected_revision: u64, read_consent: bool }
struct ReadRequest(ReadFields);
// A derived struct also accepts positional JSON arrays. Require an actual
// object without losing serde's duplicate/unknown/missing field checks.
impl<'de> Deserialize<'de> for ReadRequest {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> Visitor<'de> for Object {
            type Value = ReadRequest;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("an alias count request object") }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<ReadRequest, A::Error> {
                ReadFields::deserialize(MapAccessDeserializer::new(map)).map(ReadRequest)
            }
        }
        de.deserialize_map(Object)
    }
}
fn public_error(code: &'static str) -> &'static str {
    match code {
        AUTH | "app_account_not_found" | "app_account_revision_conflict" | "app_account_revision_invalid" | "app_account_line_invalid"
        | "app_account_session_alias_consent_required" | "app_account_session_alias_not_installed" | "app_account_session_alias_capacity"
        | "app_account_session_alias_timeout" | "app_account_session_alias_reply_invalid" => code,
        "database_unavailable" | "app_account_storage_failed" | "app_account_run_storage_failed" => "app_account_storage_failed",
        _ => "app_account_session_alias_scope_invalid",
    }
}

#[derive(Serialize)]
struct Observation { reported_rows: usize }

async fn read_count(web: WebSession, State(manager): State<Arc<AccountManager>>, Path(line): Path<String>, uri: Uri,
    input: Result<Json<ReadRequest>, JsonRejection>) -> Response {
    if uri.query().is_some() { return failure(INVALID); }
    let fields = match input {
        Ok(Json(ReadRequest(fields))) => fields,
        Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => return failure("app_account_session_alias_request_too_large"),
        Err(_) => return failure(INVALID),
    };
    let pending = match manager.session_alias_count(&line, fields.expected_revision, fields.read_consent, || web.current()) {
        Ok(pending) => pending, Err(e) => return failure(public_error(e)),
    };
    success(StatusCode::OK, Box::pin(pending).await.map(|reported_rows| Observation { reported_rows }).map_err(public_error))
}
