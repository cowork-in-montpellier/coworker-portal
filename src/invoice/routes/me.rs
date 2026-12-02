use axum::{Json, extract::State};
use serde::Serialize;
use sqlx::FromRow;
use utoipa::ToSchema;

use crate::error::AppError;
use crate::invoice::domain::format_code;
use crate::invoice::state::State as InvoiceState;
use crate::users::auth::CurrentUser;

#[derive(Serialize, ToSchema)]
pub struct CurrentVoucherInfo {
    pub voucher_unify_id: String,
    pub code: String,
    pub minutes_remaining: Option<i32>,
    /// "Monthly" or "Book"
    pub voucher_kind: String,
}

/// The user's valid vouchers of one kind: Monthly ones together, Book ones by duration.
#[derive(Serialize, ToSchema, Debug, PartialEq)]
pub struct AvailableVoucherGroup {
    /// "Monthly" or "Book"
    pub voucher_kind: String,
    /// Hours per voucher for Book vouchers; None for Monthly ones, which each run to their own end date.
    pub duration_hours: Option<i32>,
    pub count: i32,
    /// Code (XXXXX-XXXXX) of the oldest one, the one to use next.
    pub next_code: String,
}

#[derive(Serialize, ToSchema)]
pub struct MySummaryResponse {
    pub current_voucher: Option<CurrentVoucherInfo>,
    pub monthly_active_days: i32,
    pub available_vouchers: i32,
    /// `available_vouchers` in detail: Monthly first, then Book from the longest to the shortest.
    pub available_voucher_groups: Vec<AvailableVoucherGroup>,
}

#[derive(FromRow)]
struct AvailableVoucherRow {
    code: String,
    duration: i32,
    voucher_kind: String,
}

/// Groups valid vouchers, given oldest first, so each group's `next_code` is its oldest voucher.
fn group_available(rows: &[AvailableVoucherRow]) -> Vec<AvailableVoucherGroup> {
    let mut groups: Vec<AvailableVoucherGroup> = Vec::new();
    for row in rows {
        let duration_hours = (row.voucher_kind != "Monthly").then_some(row.duration);
        match groups.iter_mut().find(|g| g.voucher_kind == row.voucher_kind && g.duration_hours == duration_hours) {
            Some(group) => group.count += 1,
            None => groups.push(AvailableVoucherGroup {
                voucher_kind: row.voucher_kind.clone(),
                duration_hours,
                count: 1,
                next_code: format_code(&row.code),
            }),
        }
    }
    // None (Monthly) sorts after any Some, hence the reverse: Monthly, then the longest Book.
    groups.sort_by(|a, b| b.duration_hours.is_none().cmp(&a.duration_hours.is_none()).then(b.duration_hours.cmp(&a.duration_hours)));
    groups
}

#[derive(FromRow)]
struct UserVoucherRow {
    unify_id: String,
    code: String,
    voucher_kind: String,
}

#[utoipa::path(
    get,
    path = "/me/summary",
    tag = "Me",
    security(("bearer_auth" = [])),
    responses(
        (status = 200, description = "Dashboard summary for the authenticated user", body = MySummaryResponse),
        (status = 401, description = "Unauthorized"),
    )
)]
pub async fn my_summary(
    State(state): State<InvoiceState>,
    user: CurrentUser,
) -> Result<Json<MySummaryResponse>, AppError> {
    // Count distinct days in active_days that actually fall in the current calendar month,
    // regardless of when the bill was issued (a November bill's voucher is used in December).
    let monthly_active_days: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(DISTINCT d)
        FROM portal_voucher pv
        JOIN billjobs_bill b ON b.id = pv.bill_id
        JOIN billjobs_billline bl ON bl.id = pv.billline_id
        JOIN portal_service ps ON ps.external_service_id = bl.service_id
        CROSS JOIN unnest(pv.active_days) AS d
        WHERE b.user_id = $1
          AND ps.kind = 'Monthly'
          AND date_trunc('month', d) = date_trunc('month', CURRENT_DATE)
        "#,
    )
    .bind(user.id)
    .fetch_one(&state.db)
    .await?;

    let available_rows = sqlx::query_as::<_, AvailableVoucherRow>(
        r#"
        SELECT pv.code, pv.duration,
               -- A subquery, not a join: several services can share one billing service
               -- (e.g. both booklets), which would count their vouchers several times.
               CASE WHEN EXISTS (
                   SELECT 1 FROM portal_service ps
                   WHERE ps.external_service_id = bl.service_id AND ps.kind = 'Monthly'
               ) THEN 'Monthly' ELSE 'Book' END AS voucher_kind
        FROM portal_voucher pv
        JOIN billjobs_bill b ON b.id = pv.bill_id
        LEFT JOIN billjobs_billline bl ON bl.id = pv.billline_id
        WHERE b.user_id = $1 AND pv.status = 'Valid'
        ORDER BY pv.created_at, pv.unify_id
        "#,
    )
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;

    // No status filter: Unify is the live source of truth for who is connected.
    // A voucher whose cached DB status is stale would be missed otherwise.
    let user_vouchers = sqlx::query_as::<_, UserVoucherRow>(
        r#"
        SELECT pv.unify_id, pv.code, COALESCE(ps.kind, 'Book') AS voucher_kind
        FROM portal_voucher pv
        JOIN billjobs_bill b ON b.id = pv.bill_id
        LEFT JOIN billjobs_billline bl ON bl.id = pv.billline_id
        LEFT JOIN portal_service ps ON ps.external_service_id = bl.service_id
        WHERE b.user_id = $1
        "#,
    )
    .bind(user.id)
    .fetch_all(&state.db)
    .await?;

    let current_voucher = if user_vouchers.is_empty() {
        None
    } else {
        let active = state.unify.get_active_guests().await.unwrap_or_default();
        let voucher_map: std::collections::HashMap<&str, (&str, &str)> =
            user_vouchers.iter().map(|v| (v.unify_id.as_str(), (v.code.as_str(), v.voucher_kind.as_str()))).collect();
        active
            .into_iter()
            .find(|g| voucher_map.contains_key(g.voucher_id.as_str()))
            .map(|g| {
                let (code, kind) = voucher_map[g.voucher_id.as_str()];
                CurrentVoucherInfo {
                    code: format_code(code),
                    voucher_unify_id: g.voucher_id,
                    minutes_remaining: g.minutes,
                    voucher_kind: kind.to_string(),
                }
            })
    };

    Ok(Json(MySummaryResponse {
        current_voucher,
        monthly_active_days: monthly_active_days as i32,
        available_vouchers: available_rows.len() as i32,
        available_voucher_groups: group_available(&available_rows),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(code: &str, duration: i32, kind: &str) -> AvailableVoucherRow {
        AvailableVoucherRow { code: code.into(), duration, voucher_kind: kind.into() }
    }

    fn group(kind: &str, duration_hours: Option<i32>, count: i32, next_code: &str) -> AvailableVoucherGroup {
        AvailableVoucherGroup { voucher_kind: kind.into(), duration_hours, count, next_code: next_code.into() }
    }

    #[test]
    fn groups_by_kind_and_duration_keeping_the_oldest_code() {
        let rows = [
            row("1111100000", 5, "Book"),
            row("2222200000", 10, "Book"),
            row("3333300000", 5, "Book"),
            row("4444400000", 700, "Monthly"),
            row("5555500000", 690, "Monthly"),
            row("6666600000", 10, "Book"),
        ];

        assert_eq!(group_available(&rows), [
            group("Monthly", None, 2, "44444-00000"),
            group("Book", Some(10), 2, "22222-00000"),
            group("Book", Some(5), 2, "11111-00000"),
        ]);
    }

    #[test]
    fn no_valid_voucher_no_group() {
        assert_eq!(group_available(&[]), []);
    }
}
