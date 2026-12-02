import { z } from 'zod'
import { apiFetch } from './client'

const CurrentVoucherInfoSchema = z.object({
  voucher_unify_id: z.string(),
  code: z.string(),
  minutes_remaining: z.number().nullable(),
  voucher_kind: z.string(),
})

const AvailableVoucherGroupSchema = z.object({
  voucher_kind: z.enum(['Monthly', 'Book']),
  /** Hours per voucher; null for Monthly vouchers. */
  duration_hours: z.number().nullable(),
  count: z.number(),
  /** Code of the oldest voucher of the group, the one to use next. */
  next_code: z.string(),
})

const MySummarySchema = z.object({
  current_voucher: CurrentVoucherInfoSchema.nullable(),
  monthly_active_days: z.number(),
  available_vouchers: z.number(),
  /** Monthly first, then Book from the longest to the shortest. */
  available_voucher_groups: z.array(AvailableVoucherGroupSchema),
})

export type CurrentVoucherInfo = z.infer<typeof CurrentVoucherInfoSchema>
export type AvailableVoucherGroup = z.infer<typeof AvailableVoucherGroupSchema>
export type MySummary = z.infer<typeof MySummarySchema>

export async function fetchMySummary(): Promise<MySummary> {
  const raw = await apiFetch<unknown>('/api/me/summary')
  return MySummarySchema.parse(raw)
}
