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

#[derive(Serialize, ToSchema)]
pub struct MySummaryResponse {
    pub current_voucher: Option<CurrentVoucherInfo>,
    pub monthly_active_days: i32,
    pub available_vouchers: i32,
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

    let available_vouchers: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*)
        FROM portal_voucher pv
        JOIN billjobs_bill b ON b.id = pv.bill_id
        WHERE b.user_id = $1 AND pv.status = 'Valid'
        "#,
    )
    .bind(user.id)
    .fetch_one(&state.db)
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
        available_vouchers: available_vouchers as i32,
    }))
}
