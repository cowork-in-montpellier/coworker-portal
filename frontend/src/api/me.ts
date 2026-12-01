import { z } from 'zod'
import { apiFetch } from './client'

const CurrentVoucherInfoSchema = z.object({
  voucher_unify_id: z.string(),
  code: z.string(),
  minutes_remaining: z.number().nullable(),
  voucher_kind: z.string(),
})

const MySummarySchema = z.object({
  current_voucher: CurrentVoucherInfoSchema.nullable(),
  monthly_active_days: z.number(),
  available_vouchers: z.number(),
})

export type CurrentVoucherInfo = z.infer<typeof CurrentVoucherInfoSchema>
export type MySummary = z.infer<typeof MySummarySchema>

export async function fetchMySummary(): Promise<MySummary> {
  const raw = await apiFetch<unknown>('/api/me/summary')
  return MySummarySchema.parse(raw)
}
