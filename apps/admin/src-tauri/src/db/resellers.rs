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
    /// Cash Revenue from redeemed cards of this Reseller's batches.
    pub sales_cents: i64,
    /// The sum of this Reseller's Reseller Collections.
    pub collected_cents: i64,
    /// Reseller Uncollected: what this Reseller still owes,
    /// `sales_cents - collected_cents`.
    pub uncollected_cents: i64,
}

/// Body of create and edit: the full name and note.
#[derive(Debug, Deserialize)]
pub struct ResellerInput {
    pub name: String,
    #[serde(default)]
    pub note: Option<String>,
}

/// Sales per Reseller (ADR-0093): the Cash Revenue rows of redeemed cards,
/// attributed through each card's batch. The same rows make up Voucher Sales,
/// so the two figures cannot drift. One row per Reseller with any sales.
const RESELLER_SALES: &str = "SELECT b.reseller_id, SUM(r.amount_cents) AS sales_cents
     FROM report_cash_revenue r
     JOIN vouchers v ON v.redeemed_audit_event_id = r.audit_event_id
     JOIN voucher_batches b ON b.id = v.batch_id
     WHERE b.reseller_id IS NOT NULL
     GROUP BY b.reseller_id";

/// Reseller Collections per Reseller. One row per Reseller with any.
const RESELLER_COLLECTED: &str = "SELECT reseller_id, SUM(amount_cents) AS collected_cents
     FROM cash_collections WHERE kind = 'reseller' GROUP BY reseller_id";

/// Every Reseller's sales together; Voucher Cash Uncollected leaves them out.
pub(crate) async fn all_reseller_sales_cents(conn: &mut SqliteConnection) -> AppResult<i64> {
    Ok(sqlx::query_scalar(&format!(
        "SELECT COALESCE(SUM(sales_cents), 0) FROM ({RESELLER_SALES})"
    ))
    .fetch_one(conn)
    .await?)
}

/// What all Resellers owe together, for Cash on hand.
pub(crate) async fn total_uncollected_cents(conn: &mut SqliteConnection) -> AppResult<i64> {
    let collected: i64 = sqlx::query_scalar(&format!(
        "SELECT COALESCE(SUM(collected_cents), 0) FROM ({RESELLER_COLLECTED})"
    ))
    .fetch_one(&mut *conn)
    .await?;
    Ok(all_reseller_sales_cents(conn).await? - collected)
}

fn select_reseller() -> String {
    format!(
        "SELECT res.id, res.name, res.note, res.archived_at, res.created_at,
                COALESCE(s.sales_cents, 0), COALESCE(c.collected_cents, 0)
         FROM resellers res
         LEFT JOIN ({RESELLER_SALES}) s ON s.reseller_id = res.id
         LEFT JOIN ({RESELLER_COLLECTED}) c ON c.reseller_id = res.id"
    )
}

type ResellerRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    String,
    i64,
    i64,
);

fn from_row(
    (id, name, note, archived_at, created_at, sales_cents, collected_cents): ResellerRow,
) -> Reseller {
    Reseller {
        id,
        name,
        note,
        archived_at,
        created_at,
        sales_cents,
        collected_cents,
        uncollected_cents: sales_cents - collected_cents,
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
    Ok((name.to_owned(), clean_note(input.note.as_deref())?))
}

/// Trims an optional note and bounds it to 200 characters; empty becomes
/// `None`. Shared by Reseller records and Reseller Collections.
pub(crate) fn clean_note(note: Option<&str>) -> AppResult<Option<String>> {
    let note = note.map(str::trim).filter(|note| !note.is_empty());
    if note.is_some_and(|note| note.chars().count() > NOTE_MAX_CHARS) {
        return Err(AppError::InvalidInput(format!(
            "note must be at most {NOTE_MAX_CHARS} characters"
        )));
    }
    Ok(note.map(str::to_owned))
}

/// Refuses a name another Reseller (archived included) already holds, compared
/// the way the unique index compares: by `name_key`, the lowercased name.
async fn ensure_name_free(conn: &mut SqliteConnection, name: &str, own_id: &str) -> AppResult<()> {
    let taken: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resellers WHERE name_key = ? AND id != ?)")
            .bind(name.to_lowercase())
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

pub(crate) async fn reseller_by_id(conn: &mut SqliteConnection, id: &str) -> AppResult<Reseller> {
    sqlx::query_as::<_, ResellerRow>(&format!("{} WHERE res.id = ?", select_reseller()))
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
        "{} ORDER BY res.name COLLATE NOCASE",
        select_reseller()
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
    sqlx::query("INSERT INTO resellers (id, name, name_key, note) VALUES (?, ?, ?, ?)")
        .bind(&id)
        .bind(&name)
        .bind(name.to_lowercase())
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
    sqlx::query("UPDATE resellers SET name = ?, name_key = ?, note = ? WHERE id = ?")
        .bind(&name)
        .bind(name.to_lowercase())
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
