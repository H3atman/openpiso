//! Cash Collection (ADR-0091): the owner records emptying the coin box or
//! taking the counter's voucher cash, or a payment from a Reseller (a Reseller
//! Collection, ADR-0093). It is custody only; it never moves a sales or
//! revenue figure.
//!
//! Uncollected(kind) = all-time sales of the kind minus the sum of that kind's
//! collections. Voucher Cash also leaves out every Reseller's sales: that cash
//! is held by the Reseller, not at the counter (ADR-0093). There is
//! deliberately no timestamp cut-off: audit timestamps are second-precision,
//! so a coin can share a second with a collection.

use openpiso_core::{
    audit::{AuditActor, AuditOutcome},
    report::CashCollectionKind,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{SqliteConnection, SqlitePool};
use uuid::Uuid;

use crate::{
    audit::{self, NewAuditEvent},
    errors::{AppError, AppResult},
    reports,
};

use super::resellers;

#[derive(Debug, Clone, Serialize)]
pub struct CashCollection {
    pub kind: CashCollectionKind,
    pub amount_cents: i64,
    pub collected_at: String,
    /// Set only on a Reseller Collection.
    pub reseller_id: Option<String>,
    pub note: Option<String>,
}

/// Body of a collect request. Coin box and voucher cash carry the kind only
/// and the server computes the amount (ADR-0091); a Reseller Collection also
/// carries the Reseller, the amount the owner typed and an optional note.
///
/// Each other field is `None` when absent and `Some(None)` when sent as
/// `null`, so the kind-only rule can refuse a field by its presence.
#[derive(Debug, Deserialize)]
pub struct CollectCashInput {
    pub kind: CashCollectionKind,
    #[serde(default, deserialize_with = "present")]
    pub reseller_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    pub amount_cents: Option<Option<i64>>,
    #[serde(default, deserialize_with = "present")]
    pub note: Option<Option<String>>,
}

/// Marks a field that is in the body, `null` included.
fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::deserialize(deserializer).map(Some)
}

/// One row of a Reseller's collection history.
#[derive(Debug, Clone, Serialize)]
pub struct ResellerCollection {
    pub id: String,
    pub amount_cents: i64,
    pub collected_at: String,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CashOnHandKind {
    pub uncollected_cents: i64,
    /// `None` until the first collection of this kind.
    pub last_collection: Option<LastCollection>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LastCollection {
    pub amount_cents: i64,
    pub collected_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CashOnHand {
    pub coin_box: CashOnHandKind,
    pub voucher_cash: CashOnHandKind,
    pub resellers: ResellersOnHand,
}

/// What all Resellers owe together. Collected per Reseller, not here.
#[derive(Debug, Clone, Serialize)]
pub struct ResellersOnHand {
    pub uncollected_cents: i64,
}

async fn uncollected_cents(
    conn: &mut SqliteConnection,
    kind: CashCollectionKind,
) -> AppResult<i64> {
    let mut sales = reports::sales_total_cents(&mut *conn, kind.sales_kind()).await?;
    if kind == CashCollectionKind::VoucherCash {
        sales -= resellers::all_reseller_sales_cents(&mut *conn).await?;
    }
    let collected: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(amount_cents), 0) FROM cash_collections WHERE kind = ?",
    )
    .bind(kind.as_str())
    .fetch_one(&mut *conn)
    .await?;
    Ok(sales - collected)
}

async fn cash_on_hand_kind(
    conn: &mut SqliteConnection,
    kind: CashCollectionKind,
) -> AppResult<CashOnHandKind> {
    let last_collection = sqlx::query_as::<_, (i64, String)>(
        "SELECT amount_cents, collected_at FROM cash_collections
         WHERE kind = ? ORDER BY collected_at DESC, rowid DESC LIMIT 1",
    )
    .bind(kind.as_str())
    .fetch_optional(&mut *conn)
    .await?
    .map(|(amount_cents, collected_at)| LastCollection {
        amount_cents,
        collected_at,
    });
    Ok(CashOnHandKind {
        uncollected_cents: uncollected_cents(conn, kind).await?.max(0),
        last_collection,
    })
}

/// The Cash on hand panel's read. Independent of any report range.
pub async fn cash_on_hand(pool: &SqlitePool) -> AppResult<CashOnHand> {
    // One read transaction: every figure shares a snapshot.
    let mut tx = pool.begin().await?;
    let coin_box = cash_on_hand_kind(&mut tx, CashCollectionKind::CoinBox).await?;
    let voucher_cash = cash_on_hand_kind(&mut tx, CashCollectionKind::VoucherCash).await?;
    let resellers = ResellersOnHand {
        uncollected_cents: resellers::total_uncollected_cents(&mut tx).await?.max(0),
    };
    tx.commit().await?;
    Ok(CashOnHand {
        coin_box,
        voucher_cash,
        resellers,
    })
}

/// Records a Cash Collection. Refuses a coin box or voucher cash request that
/// carries an amount, a Reseller or a note, even as `null`, and a Reseller
/// Collection missing its Reseller or amount.
pub async fn collect_cash(pool: &SqlitePool, input: CollectCashInput) -> AppResult<CashCollection> {
    match (
        input.kind,
        input.reseller_id,
        input.amount_cents,
        input.note,
    ) {
        (CashCollectionKind::Reseller, Some(Some(reseller_id)), Some(Some(amount_cents)), note) => {
            let note = resellers::clean_note(note.flatten().as_deref())?;
            collect_from_reseller(pool, &reseller_id, amount_cents, note).await
        }
        (CashCollectionKind::Reseller, ..) => Err(AppError::InvalidInput(
            "a Reseller Collection needs a Reseller and an amount".to_owned(),
        )),
        (kind, None, None, None) => collect_everything(pool, kind).await,
        (kind, ..) => Err(AppError::InvalidInput(format!(
            "a {} collection carries only its kind",
            kind.as_str()
        ))),
    }
}

/// Records everything of `kind` (coin box or voucher cash) not yet collected.
/// The amount is computed here, inside the same `BEGIN IMMEDIATE` transaction
/// that inserts the row, so two racing calls cannot both record the same
/// cash. Refused at ₱0.
async fn collect_everything(
    pool: &SqlitePool,
    kind: CashCollectionKind,
) -> AppResult<CashCollection> {
    let mut tx = super::begin_immediate(pool).await?;
    let amount_cents = uncollected_cents(&mut tx, kind).await?;
    if amount_cents <= 0 {
        return Err(AppError::Conflict(
            "there is no uncollected cash to collect".to_owned(),
        ));
    }
    let collected_at = insert_collection(&mut tx, kind, amount_cents, None, None).await?;
    // Non-cash on purpose: the collection moves custody, not revenue.
    audit::append(
        &mut tx,
        NewAuditEvent {
            amount_cents: Some(amount_cents),
            summary: format!("Collected {} cash", kind.as_str()),
            metadata: json!({ "kind": kind.as_str() }),
            ..NewAuditEvent::simple(
                "cash_collected",
                AuditOutcome::Success,
                AuditActor::Admin,
                "",
            )
        },
    )
    .await?;
    tx.commit().await?;
    Ok(CashCollection {
        kind,
        amount_cents,
        collected_at,
        reseller_id: None,
        note: None,
    })
}

/// Records a payment of `amount_cents` from a Reseller, archived or not. The
/// cap is that Reseller's Reseller Uncollected, read in the same
/// `BEGIN IMMEDIATE` transaction that inserts the row, so payments sent at once
/// can never record more than is owed together.
async fn collect_from_reseller(
    pool: &SqlitePool,
    reseller_id: &str,
    amount_cents: i64,
    note: Option<String>,
) -> AppResult<CashCollection> {
    let kind = CashCollectionKind::Reseller;
    let mut tx = super::begin_immediate(pool).await?;
    let reseller = resellers::reseller_by_id(&mut tx, reseller_id).await?;
    if amount_cents <= 0 {
        return Err(AppError::Conflict(
            "a Reseller Collection must be more than ₱0".to_owned(),
        ));
    }
    if amount_cents > reseller.uncollected_cents {
        return Err(AppError::Conflict(format!(
            "{} owes {} cents; a payment cannot exceed it",
            reseller.name, reseller.uncollected_cents
        )));
    }
    let collected_at = insert_collection(
        &mut tx,
        kind,
        amount_cents,
        Some(reseller_id),
        note.as_deref(),
    )
    .await?;
    // Non-cash on purpose: the collection moves custody, not revenue.
    audit::append(
        &mut tx,
        NewAuditEvent {
            amount_cents: Some(amount_cents),
            summary: format!("Collected a payment from Reseller {}", reseller.name),
            metadata: json!({ "kind": kind.as_str(), "reseller_id": reseller_id, "note": note }),
            ..NewAuditEvent::simple(
                "cash_collected",
                AuditOutcome::Success,
                AuditActor::Admin,
                "",
            )
        },
    )
    .await?;
    tx.commit().await?;
    Ok(CashCollection {
        kind,
        amount_cents,
        collected_at,
        reseller_id: Some(reseller_id.to_owned()),
        note,
    })
}

/// Appends one collection row; returns its `collected_at`.
async fn insert_collection(
    conn: &mut SqliteConnection,
    kind: CashCollectionKind,
    amount_cents: i64,
    reseller_id: Option<&str>,
    note: Option<&str>,
) -> AppResult<String> {
    Ok(sqlx::query_scalar(
        "INSERT INTO cash_collections (id, kind, amount_cents, reseller_id, note)
         VALUES (?, ?, ?, ?, ?) RETURNING collected_at",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(kind.as_str())
    .bind(amount_cents)
    .bind(reseller_id)
    .bind(note)
    .fetch_one(conn)
    .await?)
}

/// One Reseller's collections, newest first.
pub async fn reseller_collections(
    pool: &SqlitePool,
    reseller_id: &str,
) -> AppResult<Vec<ResellerCollection>> {
    let mut tx = pool.begin().await?;
    resellers::reseller_by_id(&mut tx, reseller_id).await?;
    let rows = sqlx::query_as::<_, (String, i64, String, Option<String>)>(
        "SELECT id, amount_cents, collected_at, note FROM cash_collections
         WHERE reseller_id = ? ORDER BY collected_at DESC, rowid DESC",
    )
    .bind(reseller_id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows
        .into_iter()
        .map(
            |(id, amount_cents, collected_at, note)| ResellerCollection {
                id,
                amount_cents,
                collected_at,
                note,
            },
        )
        .collect())
}
