//! The shop-wide Screen Monitoring switch (ADR-0094), a key in the existing
//! `settings` table. An absent row means off, so neither a fresh database nor
//! an upgrade starts watching without an Owner's decision.

use sqlx::SqlitePool;

use crate::{
    audit::{self, NewAuditEvent},
    errors::AppResult,
};

const SETTINGS_KEY: &str = "screen_monitoring_enabled";

pub async fn enabled(pool: &SqlitePool) -> AppResult<bool> {
    Ok(
        sqlx::query_scalar::<_, String>("SELECT value FROM settings WHERE key = ?")
            .bind(SETTINGS_KEY)
            .fetch_optional(pool)
            .await?
            .is_some_and(|value| value == "true"),
    )
}

/// Store the switch and append `screen_monitoring_settings_updated` in one
/// immediate transaction. Returns the stored value, so callers echo machine
/// state rather than the request's claim.
pub async fn set_enabled(pool: &SqlitePool, next: bool) -> AppResult<bool> {
    let mut transaction = super::begin_immediate(pool).await?;
    sqlx::query(
        "INSERT INTO settings (key, value, updated_at)
         VALUES (?, ?, CURRENT_TIMESTAMP)
         ON CONFLICT(key) DO UPDATE
           SET value = excluded.value,
               updated_at = CURRENT_TIMESTAMP",
    )
    .bind(SETTINGS_KEY)
    .bind(if next { "true" } else { "false" })
    .execute(&mut *transaction)
    .await?;
    let mut event = NewAuditEvent::simple(
        "screen_monitoring_settings_updated",
        openpiso_core::audit::AuditOutcome::Success,
        openpiso_core::audit::AuditActor::Admin,
        if next {
            "Screen Monitoring enabled"
        } else {
            "Screen Monitoring disabled"
        },
    );
    event.metadata = serde_json::json!({ "enabled": next });
    audit::append(&mut transaction, event).await?;
    transaction.commit().await?;
    enabled(pool).await
}
