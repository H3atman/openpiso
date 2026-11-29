//! Reseller (ADR-0093): an owner-kept record of who buys Voucher Batches in
//! bulk. Created, edited and archived by the owner; never deleted. A Reseller
//! is not an Account and needs none.

use openpiso_core::audit::{AuditActor, AuditOutcome};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Sqlite, SqliteConnection, SqlitePool, Transaction};
use uuid::Uuid;

use crate::{
    audit::{self, NewAuditEvent},
    errors::{AppError, AppResult},
};

const NAME_MAX_CHARS: usize = 60;
const NOTE_MAX_CHARS: usize = 200;

#[derive(Debug, Clone, Serialize)]
pub struct Reseller {
    pub id: String,
    pub name: String,
    pub note: Option<String>,
    /// `None` while active.
    pub archived_at: Option<String>,
    pub created_at: String,
    /// Reseller Uncollected. Always 0 until batches can name a Reseller.
    pub uncollected_cents: i64,
}

/// Body of create and edit: the full name and note.
#[derive(Debug, Deserialize)]
pub struct ResellerInput {
    pub name: String,
    #[serde(default)]
    pub note: Option<String>,
}

const SELECT_RESELLER: &str = "SELECT id, name, note, archived_at, created_at FROM resellers";

type ResellerRow = (String, String, Option<String>, Option<String>, String);

fn from_row((id, name, note, archived_at, created_at): ResellerRow) -> Reseller {
    Reseller {
        id,
        name,
        note,
        archived_at,
        created_at,
        uncollected_cents: 0,
    }
}

/// Trims and bounds the name (1–60 characters) and note (≤ 200, empty → None).
fn validate(input: &ResellerInput) -> AppResult<(String, Option<String>)> {
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > NAME_MAX_CHARS {
        return Err(AppError::InvalidInput(format!(
            "Reseller name must be 1 to {NAME_MAX_CHARS} characters"
        )));
    }
    let note = input
        .note
        .as_deref()
        .map(str::trim)
        .filter(|note| !note.is_empty());
    if note.is_some_and(|note| note.chars().count() > NOTE_MAX_CHARS) {
        return Err(AppError::InvalidInput(format!(
            "Reseller note must be at most {NOTE_MAX_CHARS} characters"
        )));
    }
    Ok((name.to_owned(), note.map(str::to_owned)))
}

/// Refuses a name another Reseller (archived included) already holds, compared
/// the way the unique index compares: ASCII case-insensitively.
async fn ensure_name_free(conn: &mut SqliteConnection, name: &str, own_id: &str) -> AppResult<()> {
    let taken: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM resellers WHERE name = ? COLLATE NOCASE AND id != ?)",
    )
    .bind(name)
    .bind(own_id)
    .fetch_one(&mut *conn)
    .await?;
    if taken {
        return Err(AppError::Conflict(format!(
            "a Reseller named {name} already exists"
        )));
    }
    Ok(())
}

async fn reseller_by_id(conn: &mut SqliteConnection, id: &str) -> AppResult<Reseller> {
    sqlx::query_as::<_, ResellerRow>(&format!("{SELECT_RESELLER} WHERE id = ?"))
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .map(from_row)
        .ok_or_else(|| AppError::NotFound("Reseller".to_owned()))
}

async fn append_admin_event(
    tx: &mut Transaction<'_, Sqlite>,
    event_type: &str,
    summary: String,
    reseller: &Reseller,
) -> AppResult<()> {
    let mut event = NewAuditEvent::simple(
        event_type,
        AuditOutcome::Success,
        AuditActor::Admin,
        &summary,
    );
    event.metadata = json!({
        "reseller_id": &reseller.id,
        "name": &reseller.name,
        "note": &reseller.note,
    });
    audit::append(tx, event).await?;
    Ok(())
}

/// Every Reseller, archived included, by name.
pub async fn list_resellers(pool: &SqlitePool) -> AppResult<Vec<Reseller>> {
    let rows = sqlx::query_as::<_, ResellerRow>(&format!(
        "{SELECT_RESELLER} ORDER BY name COLLATE NOCASE"
    ))
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(from_row).collect())
}

pub async fn create_reseller(pool: &SqlitePool, input: &ResellerInput) -> AppResult<Reseller> {
    let (name, note) = validate(input)?;
    let id = Uuid::new_v4().to_string();
    let mut tx = super::begin_immediate(pool).await?;
    ensure_name_free(&mut tx, &name, &id).await?;
    sqlx::query("INSERT INTO resellers (id, name, note) VALUES (?, ?, ?)")
        .bind(&id)
        .bind(&name)
        .bind(&note)
        .execute(&mut *tx)
        .await?;
    let reseller = reseller_by_id(&mut tx, &id).await?;
    append_admin_event(
        &mut tx,
        "reseller_created",
        format!("Reseller {name} created"),
        &reseller,
    )
    .await?;
    tx.commit().await?;
    Ok(reseller)
}

/// Replaces the name and note. Archived Resellers can be edited too.
pub async fn update_reseller(
    pool: &SqlitePool,
    id: &str,
    input: &ResellerInput,
) -> AppResult<Reseller> {
    let (name, note) = validate(input)?;
    let mut tx = super::begin_immediate(pool).await?;
    let before = reseller_by_id(&mut tx, id).await?;
    ensure_name_free(&mut tx, &name, id).await?;
    sqlx::query("UPDATE resellers SET name = ?, note = ? WHERE id = ?")
        .bind(&name)
        .bind(&note)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let reseller = reseller_by_id(&mut tx, id).await?;
    append_admin_event(
        &mut tx,
        "reseller_updated",
        format!("Reseller {} updated", before.name),
        &reseller,
    )
    .await?;
    tx.commit().await?;
    Ok(reseller)
}

/// Archives an active Reseller; archiving twice is a conflict. There is no
/// way back to active (ADR-0093).
pub async fn archive_reseller(pool: &SqlitePool, id: &str) -> AppResult<Reseller> {
    let mut tx = super::begin_immediate(pool).await?;
    let before = reseller_by_id(&mut tx, id).await?;
    if before.archived_at.is_some() {
        return Err(AppError::Conflict(
            "Reseller is already archived".to_owned(),
        ));
    }
    sqlx::query("UPDATE resellers SET archived_at = CURRENT_TIMESTAMP WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let reseller = reseller_by_id(&mut tx, id).await?;
    append_admin_event(
        &mut tx,
        "reseller_archived",
        format!("Reseller {} archived", reseller.name),
        &reseller,
    )
    .await?;
    tx.commit().await?;
    Ok(reseller)
}
