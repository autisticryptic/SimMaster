//! Jegotrip App-account summaries. No passwords, App tokens or SDK-ready cache.
use super::{valid_attempt_id, Error};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use ring::rand::{SecureRandom, SystemRandom};

const STORAGE:&str="app_login_storage_failed";
#[derive(Debug,Clone,Serialize)]
pub struct JegotripAccountView {
    pub account_id:String,
    pub masked_login_name:String,
    pub masked_number:String,
    /// Last successful App authentication/user-info result, not a live grant.
    pub last_authenticated_at:i64,
    pub configuration_revision:u64,
    pub voice_line_id:Option<String>,
}
pub(super) fn initialize(conn:&Connection)->Result<(),&'static str> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS jegotrip_accounts (
        account_id TEXT PRIMARY KEY, identity_key BLOB NOT NULL UNIQUE,
        masked_login_name TEXT NOT NULL, masked_number TEXT NOT NULL,
        last_authenticated_at INTEGER NOT NULL, configuration_revision INTEGER NOT NULL,
        voice_line_id TEXT
    );").map_err(|_|STORAGE)
}
pub(super) fn valid_mask(mask:&str)->bool {
    mask.starts_with("***") && mask.len()<=7 && mask[3..].bytes().all(|b|b.is_ascii_digit())
}
fn valid_hint(hint:&str)->bool {
    hint.strip_suffix("***").is_some_and(|prefix|prefix.chars().count()==1 && !prefix.chars().any(char::is_control))
}
fn decode(row:&rusqlite::Row<'_>)->rusqlite::Result<JegotripAccountView> {
    let id:String=row.get(0)?;let hint:String=row.get(1)?;let number:String=row.get(2)?;
    let revision:i64=row.get(4)?;let line:Option<String>=row.get(5)?;
    if !valid_attempt_id(&id) || !valid_hint(&hint) || !valid_mask(&number) || revision<0
        || line.as_ref().is_some_and(|v|!super::super::account_store::valid_line_id(v)) {return Err(rusqlite::Error::InvalidQuery);}
    Ok(JegotripAccountView {account_id:id,masked_login_name:hint,masked_number:number,
        last_authenticated_at:row.get(3)?,configuration_revision:revision as u64,voice_line_id:line})
}
const COLUMNS:&str="CASE WHEN typeof(account_id)='text' AND length(CAST(account_id AS BLOB))=32 THEN account_id END,
    CASE WHEN typeof(masked_login_name)='text' AND length(CAST(masked_login_name AS BLOB)) BETWEEN 4 AND 7 THEN masked_login_name END,
    CASE WHEN typeof(masked_number)='text' AND length(CAST(masked_number AS BLOB)) BETWEEN 3 AND 7 THEN masked_number END,
    last_authenticated_at,configuration_revision,
    CASE WHEN voice_line_id IS NULL THEN NULL WHEN typeof(voice_line_id)='text' AND length(CAST(voice_line_id AS BLOB))=44 THEN voice_line_id ELSE '' END";
pub(super) fn list(conn:&Connection)->Result<Vec<JegotripAccountView>,&'static str> {
    let mut stmt=conn.prepare(&format!("SELECT {COLUMNS} FROM jegotrip_accounts ORDER BY last_authenticated_at DESC,rowid DESC LIMIT 64")).map_err(|_|STORAGE)?;
    let rows=stmt.query_map([],decode).map_err(|_|STORAGE)?;
    rows.collect::<Result<Vec<_>,_>>().map_err(|_|STORAGE)
}
/// Compare the provider-confirmed identity before linking an alias, writing a
/// summary or requesting telephone service. An unscoped add cannot rebind an
/// existing line. A standalone receiver must match both stored identities.
pub(super) fn check_target(conn: &Connection, key: &[u8], target: Option<&super::LineTarget>, identity: &str)
    -> Result<(), &'static str> {
    let row: Option<(String, Option<String>)> = conn.query_row(
        "SELECT account_id, voice_line_id FROM jegotrip_accounts WHERE identity_key=?1", [key],
        |r| Ok((r.get(0)?, r.get(1)?))).optional().map_err(|_| STORAGE)?;
    if let Some(expected) = target.and_then(|t| t.account_id.as_deref()) {
        if row.as_ref().map(|r| r.0.as_str()) != Some(expected) { return Err("app_login_identity_mismatch"); }
    }
    let linked = row.as_ref().and_then(|r| r.1.as_deref());
    let receiver = target.and_then(|t| t.receiver.as_ref());
    if linked.is_some() && linked != receiver.map(|r| r.line_id.as_str()) { return Err("app_login_line_conflict"); }
    if let Some(r) = receiver {
        let other: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM jegotrip_accounts WHERE voice_line_id=?1 AND identity_key<>?2)",
            params![r.line_id, key], |row| row.get(0)).map_err(|_| STORAGE)?;
        let current = super::super::account_store::load(conn, &r.line_id).map_err(|_| STORAGE)?.ok_or("app_login_line_conflict")?;
        if other || current.metadata.revision != r.revision { return Err("app_login_line_conflict"); }
        let credentials = &current.config.credentials;
        if credentials.sdk.account_identity.expose_to_backend() != identity || credentials.hosting.sip_number.expose_to_backend() != identity {
            return Err("app_login_identity_mismatch");
        }
    }
    Ok(())
}
pub(super) fn record(conn:&Connection,key:&[u8],hint:&str,mask:&str,revision:u64,now:i64)->Result<String,Error> {
    if key.len()!=32 || !valid_hint(hint)
        || !valid_mask(mask) || revision>i64::MAX as u64 {return Err(Error::new(STORAGE));}
    let tx=rusqlite::Transaction::new_unchecked(conn,TransactionBehavior::Immediate).map_err(|_|Error::new(STORAGE))?;
    let old:Option<String>=tx.query_row("SELECT account_id FROM jegotrip_accounts WHERE identity_key=?1",[key],|r|r.get(0)).optional().map_err(|_|Error::new(STORAGE))?;
    let id=if let Some(id)=old {
        if !valid_attempt_id(&id) {return Err(Error::new(STORAGE));} id
    } else {
        let count:i64=tx.query_row("SELECT COUNT(*) FROM jegotrip_accounts",[],|r|r.get(0)).map_err(|_|Error::new(STORAGE))?;
        if count>=64 {return Err(Error::new("app_login_account_limit"));}
        let mut bytes=[0u8;16];SystemRandom::new().fill(&mut bytes).map_err(|_|Error::new("app_login_entropy_failed"))?;
        bytes.iter().map(|b|format!("{b:02x}")).collect::<String>()
    };
    tx.execute("INSERT INTO jegotrip_accounts(account_id,identity_key,masked_login_name,masked_number,last_authenticated_at,configuration_revision)
        VALUES(?1,?2,?3,?4,?5,?6) ON CONFLICT(identity_key) DO UPDATE SET
        masked_login_name=excluded.masked_login_name,masked_number=excluded.masked_number,
        last_authenticated_at=excluded.last_authenticated_at,configuration_revision=excluded.configuration_revision",
        params![id,key,hint,mask,now,revision as i64]).map_err(|_|Error::new(STORAGE))?;
    tx.commit().map_err(|_|Error::new(STORAGE))?;Ok(id)
}
pub(super) fn link_voice_line(conn:&Connection,id:&str,line:&str)->Result<(),&'static str> {
    let changed=conn.execute("UPDATE jegotrip_accounts SET voice_line_id=?1 WHERE account_id=?2",params![line,id]).map_err(|_|STORAGE)?;
    if changed==1 {Ok(())}else{Err(STORAGE)}
}
/// Only the stored identity key, used to bind a durable device identity to an
/// existing account without exposing the key through any API.
pub(super) fn identity_key(conn:&Connection,account_id:&str)->Result<Option<Vec<u8>>,&'static str> {
    if !valid_attempt_id(account_id) { return Err("app_login_request_invalid"); }
    let key: Option<Vec<u8>>=conn.query_row("SELECT CASE WHEN typeof(identity_key)='blob' AND length(identity_key)=32 THEN identity_key END FROM jegotrip_accounts WHERE account_id=?1",[account_id],|row|row.get(0))
        .optional().map_err(|_|STORAGE)?;
    if key.as_ref().is_some_and(|k| k.len()!=32) { return Err(STORAGE); }
    Ok(key)
}
