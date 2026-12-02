# Domain design

The backend (`src/`) is organized as hexagonal/DDD-lite **modules**: `users`, `invoice`,
`calendar`, `sutom`, `lunch`. Each module owns its domain types, DB access, HTTP routes, background tasks
and config slice. Modules only depend on each other through small published surfaces
("ports"); this document lists, per module, its domain types, the ports it defines or
implements, its adapters, and its references to other modules.

## Module map

| Module | Owns (domain) | References other modules | Ports defined | Ports/extractors implemented for other modules |
|---|---|---|---|---|
| [`users`](#module-users) | `User`, invitations, password reset | — | `auth::HasJwt`, `auth::CurrentUser` (shared auth contract) | `invoice::ports::BillingDirectory` via `users::adapters::PgBillingDirectory`, `sutom::ports::PlayerDirectory` via `users::adapters::PgPlayerDirectory`, `lunch::ports::MemberDirectory` via `users::adapters::PgMemberDirectory` |
| [`invoice`](#module-invoice) | `Service`, `Bill`, `Voucher`, `VoucherSpec`, `VoucherStatus` | `users::auth::{HasJwt, CurrentUser}` | `ports::BillingDirectory` | — |
| [`calendar`](#module-calendar) | `Room`, `Booking` (own SQLite database) | `users::auth::{HasJwt, CurrentUser}` | — | — |
| [`sutom`](#module-sutom) | `DailyWord`, `Attempt`, `LetterStatus`, par & leaderboard points (own SQLite database) | `users::auth::{HasJwt, CurrentUser}` | `ports::PlayerDirectory` | — |
| [`lunch`](#module-lunch) | `Place`, `Rating`, `Intention` — Pause-déj (own SQLite database) | `users::auth::{HasJwt, CurrentUser}` | `ports::MemberDirectory` | — |

There is no direct coupling between `invoice`, `calendar`, `sutom` and `lunch`.

## Shared kernel

Lives at the crate root, not owned by any single module:

- `src/error.rs` — `AppError` (`Database`, `Internal`, `External`, `NotFound`, `Unauthorized`, `BadRequest`), the shared error/response type used across modules.
- `src/config.rs` — `InfraConfig`: `DATABASE_URL`, `LISTEN_ADDR`, TLS cert/key paths. The only genuinely cross-module env vars.
- `src/sqlite.rs` — opens a module's own SQLite database (file and directory created on first use, WAL, foreign keys on). Used by `sutom`, `calendar` and `lunch`, each with its own file and its own migrations.
- `src/backup.rs` — daily backup of the `sutom`, `calendar` and `lunch` SQLite databases (see [SQLite backups](#sqlite-backups)).
- `src/openapi.rs` — top-level `ApiDoc`, merged at startup with each module's own `openapi::ApiDoc`.
- `src/main.rs` — composition root: connects the shared `PgPool`, runs migrations, builds the shared `JwtService`, constructs each module's `State`, wires cross-module adapters (e.g. `PgBillingDirectory` into `invoice::State`), registers background tasks, and mounts each module's router.

### SQLite backups

Every night (`SQLITE_BACKUP_CRON`, default `0 30 3 * * *`, Paris time), each SQLite database
is backed up to `SQLITE_BACKUP_DIR` (default `data/backups`; in production
`/var/backups/coworker-portal`, see the systemd unit) as `<name>-<YYYY-MM-DD>.db`. The
`SQLITE_BACKUP_KEEP` (default 7, a week) most recent backups of each database are kept;
older ones are deleted after each successful backup. Backups stay
on the same machine: they guard against a broken database or a bad change, not against
losing the disk.

The databases run in WAL mode, so their files must not be copied while the app runs. The
backup is made by SQLite itself (`VACUUM INTO`, a consistent snapshot in a single file, without
WAL), written under a `.tmp` name, checked with `PRAGMA integrity_check`, and only then renamed.
A failed backup is logged (`SQLite backup failed`) and leaves the previous ones in place.

To restore one, with the service stopped, replace the database and drop its WAL files, which
belong to the old one:

```bash
sudo systemctl stop coworker-portal
cd /var/lib/coworker-portal
sudo rm -f calendar.db-wal calendar.db-shm
sudo cp /var/backups/coworker-portal/calendar-2026-12-01.db calendar.db
sudo systemctl start coworker-portal
```

---

## Module: `users`

Owns authentication, user profile, member invitations and password reset.

### Domain types

User : A user of the space
```typescript
type User = {
    id: int
    username: string
    password: string
    firstname: string
    lastName: string
    email: string
    billingAddress: string
}
```

> `billingAddress` lives in `billjobs_userprofile` (external table). Within this module
> it is read/written as part of the user's profile; for `invoice`, it is exposed read-only
> through the `BillingDirectory` port (see [Module: invoice](#module-invoice)).

### Cross-module exports

`users::auth` defines the shared authentication contract used by every module that needs
to authenticate requests:

- **`HasJwt`** — `fn jwt(&self) -> &JwtService`. Implemented by `users::State`,
  `invoice::State` and `calendar::State`, each holding an `Arc<JwtService>` constructed
  once in `main.rs` and cloned into every module state.
- **`CurrentUser`** — `FromRequestParts` extractor, generic over any `S: HasJwt + Send + Sync`.
  Verifies the `Authorization: Bearer <jwt>` header, checks that `token_type = "access"`
  (refresh tokens are rejected), and yields `{ id, first_name }`. Used by `invoice` (bills,
  vouchers, services routes) and `calendar` (booking creation/deletion).

### Ports implemented for other modules

- **`sutom::ports::PlayerDirectory`** is implemented by
  `users::adapters::PgPlayerDirectory` (`src/users/adapters/player_directory.rs`): players'
  names from `auth_user` for the SUTOM scoreboards, which live in their own database.
- **`invoice::ports::BillingDirectory`** is implemented by
  `users::adapters::PgBillingDirectory` (`src/users/adapters/billing_directory.rs`), a thin
  wrapper over `SELECT billing_address FROM billjobs_userprofile WHERE user_id = $1` on the
  shared `PgPool`. The trait is *defined* in `invoice` (it's the consumer), but the
  implementation lives in `users` since it owns the knowledge of `billjobs_userprofile`.

### References to other modules

None — `users` has no dependency on `invoice` or `calendar`.

### Postgres

This app reads from (no schema ownership):

**`auth_user`** → `User`
| Column | Type | Notes |
|--------|------|-------|
| `id` | int4 | |
| `username` | varchar(150) | |
| `password` | varchar(128) | Django PBKDF2-SHA256 format |
| `first_name` | varchar(150) | |
| `last_name` | varchar(150) | |
| `email` | varchar(254) | |
| `is_active` | boolean | filter on login |

**`billjobs_userprofile`** — `billing_address` read/written for profile and exposed via `BillingDirectory`

This app owns the schema and data for:

**`portal_invitation_tokens`**
| Column | Type | Notes |
|--------|------|-------|
| `id` | SERIAL PK | — |
| `email` | VARCHAR(254) | invited email address |
| `invited_by` | INTEGER FK → `auth_user.id` | audit trail |
| `token` | VARCHAR(64) UNIQUE | 64-char alphanumeric, index on `(token)` and `(email)` |
| `expires_at` | TIMESTAMPTZ | `NOW() + 48 hours` |
| `used_at` | TIMESTAMPTZ nullable | set when the invitation is accepted |

**`portal_password_reset_tokens`**
| Column | Type | Notes |
|--------|------|-------|
| `id` | SERIAL PK | — |
| `user_id` | INTEGER FK → `auth_user.id` | |
| `token` | VARCHAR(64) UNIQUE | 64-char alphanumeric, index on `(token)` |
| `expires_at` | TIMESTAMPTZ | `NOW() + 30 minutes` |
| `used_at` | TIMESTAMPTZ nullable | set when the password is reset |

### Features

#### Login as a user
As a coworker I want to connect to this application.

Acceptance criteria :
 - User can connect with a username / password (or email / password)
 - Login returns two tokens: an **access token** and a **refresh token**, both stateless JWTs signed with `JWT_SECRET`, distinguished by a `token_type` claim (`"access"` or `"refresh"`)
 - The access token is used for all authenticated API calls (48h default TTL)
 - The refresh token is used exclusively to renew the session (48h default TTL, or 45 days if `remember_me` is true)
 - Login accepts an optional `remember_me: bool` field (default false); when true, the refresh token is issued with a longer TTL configured by `JWT_REMEMBER_ME_HOURS`

**Token claims** (`Claims`):

| Claim | Type | Description |
|-------|------|-------------|
| `sub` | int | user id (`auth_user.id`) |
| `username` | string | Django username |
| `first_name` | string | display name |
| `token_type` | string | `"access"` or `"refresh"` |
| `iat` | u64 | issued-at timestamp |
| `exp` | u64 | expiry timestamp |

**Environment variables:**

| Variable | Default | Description |
|----------|---------|-------------|
| `JWT_SECRET` | _(required)_ | Signing secret for all JWTs; rotating it invalidates all active sessions |
| `JWT_EXPIRY_HOURS` | `48` | Access token TTL in hours |
| `JWT_REFRESH_EXPIRY_HOURS` | `48` | Refresh token TTL in hours |
| `JWT_REMEMBER_ME_HOURS` | `1080` | Refresh token TTL when `remember_me = true` (1080h = 45 days) |

#### Token renewal
A user whose access token has expired can silently renew their session without re-entering credentials, as long as their refresh token is still valid.

**Flow:**
1. Client sends `POST /api/auth/renew` with `{ refresh_token }`
2. Backend verifies the JWT signature and expiry
3. Backend checks `token_type = "refresh"` — returns 401 if an access token is submitted
4. Backend loads the user from `auth_user` — returns 401 if the user is inactive
5. Backend cross-checks `claims.username == user.username` — returns 401 on mismatch (defense in depth against crafted tokens)
6. Backend issues a new access token and a new refresh token
7. Response: `{ token, refresh_token }`

Rotating `JWT_SECRET` immediately invalidates all access and refresh tokens, forcing all users to re-login.

#### Password reset
A user who forgot their password can request a reset link by email and set a new password.

**Flow:**
1. User submits their email to `/forgot-password` (no auth required)
2. If an active account exists for that email, any pending unused reset tokens for the
   user are deleted, a 64-char alphanumeric token is generated (up to 5 retries on UNIQUE
   collision) and stored in `portal_password_reset_tokens`, valid for 30 minutes
3. An email is sent with a link to `{APP_BASE_URL}/reset-password?token=…`
4. User submits the token + new password to `/reset-password`
5. Backend validates the token (exists, not used, not expired) and the new password
   (8+ chars), updates `auth_user.password` (Django PBKDF2-SHA256 hash), and marks the
   token as used

> The endpoint always returns 200 regardless of whether the email exists, to avoid
> leaking account existence.

#### Profile
A logged-in user can view and update their own profile.

- `GET /profile` / `PUT /profile` — view/update `first_name`, `last_name`, `email`,
  `billing_address` (`billjobs_userprofile`)
- `POST /change-password` — change password given the current password (verified against
  the stored Django hash) and a new password meeting the same requirements as reset

#### Member Invitations
Authenticated members can invite new users by email. The invited person receives a time-limited link to create their own account without requiring admin intervention.

**Flow:**
1. Authenticated user submits an email via `/invite`
2. Backend checks the email is not already registered
3. A 64-char alphanumeric token is generated (with up to 5 retries on UNIQUE collision) and stored in `portal_invitation_tokens`; any existing unused invitations for the same email are deleted first
4. An email is sent to the invitee with a link to `/accept-invite?token=…`, valid for 48 hours
5. Invitee opens the link, fills in username, first name, last name, and password
6. Backend validates the token (not expired, not used), checks username availability, creates `auth_user` and an empty `billjobs_userprofile`, then invalidates all pending invitations for that email
7. Invitee is redirected to `/login`

**Business rules:**
- The invited email must not belong to an existing active `auth_user`
- Accepting any invitation invalidates all other pending invitations for the same email
- New users start with an empty `billjobs_userprofile.billing_address`; they can update it from their profile page
- Password must meet the same requirements as the change-password form (8+ chars, at least one digit, one lowercase, one uppercase)

---

## Module: `invoice`

Owns services, bills, vouchers (member and guest), Unify provisioning, and the Django PDF proxy.

### Domain types

Service : A commercial offer that user subscribe. Example : (10 days coupons, 1 Month full access, 1 Month 10 days access, ...)
This app owns the `service` table. Multiple services can map to the same `externalServiceId`, allowing different voucher specs for the same billing product.
```typescript
type Service = {
    id: int
    name: string
    description: string
    price: float
    voucherSpec: VoucherSpec
    externalServiceId: int  // references billjobs_service.id — used only when writing billjobs_billline
    isAvailable: boolean
}

type VoucherSpec = 
    | {kind: "Monthly"} // duration for Monthly service is to create one voucher valid for 30 days, expiring at 23:59:59 on the 30th day from creation (e.g. created April 15 → expires May 15 at midnight)
    | {
        kind: "Book"
        amount: int
        duration: int
    } 
```

Bill: A user buy of a service. When reading bills from the external system, a bill may reference a service that is not known to this application (created before this app existed, or via a removed service). The read model therefore distinguishes two variants:

```typescript
type Bill =
    | ManagedBill    // bill line maps to a service owned by this app
    | UnmanagedBill  // bill line references an unknown external service

type ManagedBill = {
    kind: "Managed"
    id: int
    number: string   // format: FYYYYMMNNN — see LastNumberCompute below
    user: User       // ref — see Module: users
    service: Service // ref — our internal service, resolved via external_service_id
    date: DateTime
    amount: float
    isPaid: boolean  // read from billjobs_bill."isPaid"; always false at creation
    issuerAddress: string
    billingAddress: string
    vouchers: [Voucher] // ref

    // invariant: number is computed at creation
    // invariant: date is computed at creation as system time
    // invariant: amount is a copy of service.price at creation time
    // invariant: isPaid is owned by the external system — this app never writes it
    // invariant: once created Bill is immutable from this app's perspective
}

type UnmanagedBill = {
    kind: "Unmanaged"
    id: int
    number: string
    date: DateTime
    amount: float
    isPaid: boolean  // read from billjobs_bill."isPaid"
    // no service ref — the bill line's service_id does not match any service.external_service_id
    // no vouchers — only bills created by this app have vouchers in our voucher table
}
```

> **Resolution rule:** when loading a bill, a correlated subquery looks for a `billjobs_billline` row whose `service_id` matches any `service.external_service_id`. The first match wins (`LIMIT 1`). If no match is found the bill is `Unmanaged`. Multi-line bills (created externally) are handled safely by this rule — only the first managed line is used.

Voucher: Represent access coupon a User can use in the coworking space.
Vouchers are persisted locally after being provisioned on Unify at invoice creation time. The stored `unifyId` enables later validity checks against the Unify edge without re-querying by note.
```typescript
type Voucher = {
    id: int           // local DB id
    unifyId: string   // Unify _id (MongoDB ObjectId) — immutable reference
    code: string      // 10-digit code from Unify, display as XXXXX-XXXXX
    createdAt: DateTime
    duration: int     // in hours
    status: VoucherStatus

    // invariant: unifyId and code are set at creation from Unify response and never updated
    // invariant: createdAt is computed at creation as system time
    // invariant: duration unit is always hours
    // invariant: duration is computed based on Service voucher spec — see MonthlyVoucherDuration
    // invariant: status is refreshed by the validity check command, not at creation
}

type VoucherStatus =
    | { kind: "Valid" }
    | { kind: "Used" }
    | { kind: "Expired" }
    | { kind: "Unknown" }  // Unify unreachable or voucher not found
```

### References to other modules

- **`users::auth::{HasJwt, CurrentUser}`** — `invoice::State` implements `HasJwt`
  (holds the shared `Arc<JwtService>`); the `bills`, `vouchers` and `services` routes use
  `CurrentUser` to authenticate and scope queries to the calling user. Guest routes
  (`/buy`, `/buy/summary/:guestToken`) are unauthenticated by design.

### Ports defined

- **`invoice::ports::BillingDirectory`** (`src/invoice/ports.rs`):
  ```rust
  #[async_trait]
  pub trait BillingDirectory: Send + Sync {
      async fn billing_address(&self, user_id: i32) -> anyhow::Result<String>;
  }
  ```
  Used when creating member and guest bills to populate `billing_address`. Implemented by
  `users::adapters::PgBillingDirectory` (see [Module: users](#module-users)) and injected
  into `invoice::State` as `Arc<dyn BillingDirectory>` from `main.rs`.

### Internal adapters

- **`invoice::unify::UnifyClient`** trait, with two adapters selected at startup via
  `invoice::Config.unify.mode`:
  - `invoice::unify::mock::MockUnifyClient` — in-memory fake for local/dev use
  - `invoice::unify::real::RealUnifyClient` — talks to the real Unify controller (cookie-auth, see [Edges → Unify](#unify))
- **`invoice::django_pdf`** — acquires/caches a Django superuser session
  (`acquire_django_session`) and proxies bill/voucher PDF generation
  (`fetch_django_pdf`, `proxy_bill_pdf`) to the external django-billjobs app. The cached
  session lives in `invoice::State.superuser_session: Arc<RwLock<Option<String>>>`,
  acquired once at startup and re-acquired on a 403.

### Business rules

#### Monthly voucher duration derivation

**MonthlyVoucherDuration** — Duration computation for `Monthly` vouchers

When creating a voucher for a `Monthly` service, the duration is exactly 30 days, expiring at 23:59:59 on the 30th day from the creation date.

Rule:
- `expiryDay = creationDate + 30 days`
- `end = expiryDay at 23:59:59 UTC`
- `duration = ceil((end - createdAt) in hours)`

Example: created on April 15th at 14:00 UTC → expiry day is May 15th → end is May 15th 23:59:59 UTC → duration ≈ 730 hours.

> **Invariant:** the duration is computed at creation time and frozen.

#### Bill last number compute

**LastNumberCompute** — Bill number generation rule

Format: `F` + `YYYYMM` + `NNN`
- `F` — fixed prefix (Facture)
- `YYYYMM` — year and month of the bill date
- `NNN` — 3-digit zero-padded incremental counter

The counter is computed at creation time by fetching the last saved bill and incrementing its counter:
- If no bill exists yet → `001`
- Otherwise → parse the last 3 chars of the latest bill number as an integer, increment by 1, zero-pad to 3 digits

The counter is **global** (not per-month): a new month does not reset it. Example sequence: `F202604003` → `F202605004`.

> **Invariant:** `number` is immutable once set. It must be assigned at creation and never updated.
> **Caution:** the increment must be computed atomically (DB sequence or row lock) to prevent duplicates under concurrent bill creation.

### Postgres

All int are stored as int4.

This app owns the schema and data for:

**`portal_service`** → `Service`
| Column | Type | Notes |
|--------|------|-------|
| `id` | int4 | |
| `name` | varchar(256) | |
| `description` | text | |
| `price` | float8 | |
| `kind` | varchar(10) | `'Monthly'` or `'Book'` |
| `amount` | int4 | null for Monthly; number of vouchers for Book |
| `duration` | int4 | null for Monthly; hours per voucher for Book |
| `external_service_id` | int4 | references billjobs_service.id |
| `is_available` | boolean | filter on listing |
| `is_guest_available` | boolean | default false; must be true to appear in guest service list |

**`portal_voucher`** → `Voucher`
| Column | Type | Notes |
|--------|------|-------|
| `unify_id` | varchar(50) | primary key; Unify ObjectId |
| `bill_id` | int4 | FK → billjobs_bill.id |
| `unify_create_time` | int8 | Unix timestamp from Unify create response |
| `code` | varchar(10) | 10-digit code; displayed as XXXXX-XXXXX |
| `created_at` | timestamptz | |
| `duration` | int4 | hours |
| `status` | varchar(10) | mutable; updated by validity check |
| `active_days` | date[] | append-only diary of dates the voucher had at least one active guest; empty array for non-monthly vouchers |

**`portal_guest_bill`** — guest token → bill mapping
| Column | Type | Notes |
|--------|------|-------|
| `guest_token` | uuid | primary key; randomly generated at guest bill creation |
| `bill_id` | int4 | FK → billjobs_bill.id |

This app reads/writes the shared django-billjobs schema (no schema ownership):

> **Anti-pattern:** we directly access the database of the existing invoicing app (django-billjobs). This is intentional and temporary — the target is to switch to an API contract later.

**`auth_user`** — read for `user_id` references on bills (the `User` domain type itself is owned by [Module: users](#module-users))

**`billjobs_service`** — referenced by `service.external_service_id`; no longer read directly by this app
| Column | Type | Notes |
|--------|------|-------|
| `id` | int4 | only used as FK target in billjobs_billline |
| `reference` | varchar(5) | |

This app writes to (anti-pattern, compatible with shared invoicing schema):

**`billjobs_bill`** → `Bill`
| Column | Type | Notes |
|--------|------|-------|
| `id` | int4 | |
| `number` | varchar(16) | unique, see LastNumberCompute |
| `user_id` | int4 | FK → auth_user.id |
| `billing_date` | date | set at creation |
| `amount` | float8 | copy of service.price |
| `issuer_address` | varchar(1024) | |
| `billing_address` | varchar(1024) | copied from user profile via `BillingDirectory` |
| `isPaid` | boolean | always false at creation; updated by external system only |

**`billjobs_billline`** → persistence detail for `Bill`, not in core domain
| Column | Type | Notes |
|--------|------|-------|
| `id` | int4 | |
| `bill_id` | int4 | FK → billjobs_bill.id |
| `service_id` | int4 | FK → billjobs_service.id |
| `quantity` | int2 | always 1 |
| `total` | float8 | = amount (service.price at creation) |
| `note` | varchar(1024) | left empty |

### Edges

#### Unify

Vouchers are managed by Unify via a cookie-authenticated API. The app must login first and carry the `unifises` session cookie on every request.

##### Authentication
`POST /api/login` → receive `unifises` cookie → attach to all subsequent calls.

##### Create vouchers
`POST /api/s/{site}/cmd/hotspot`

Domain → Unify field mapping:

| Domain | Unify field | Notes |
|--------|-------------|-------|
| `VoucherSpec.amount` (Book) / `1` (Monthly) | `n` | number of vouchers to generate |
| `VoucherSpec` duration | `expire_number` | hours value (see below) |
| *(fixed)* | `expire_unit` | always `60` (hour multiplier) |
| *(fixed)* | `quota` | always `2` (phone + computer) |
| `FYYYYMMNNN_FirstName` | `note` | bill number + `_` + user firstname |

Duration mapping per spec kind:
- `Book`: `expire_number = VoucherSpec.duration` (already in hours)
- `Monthly`: `expire_number = MonthlyVoucherDuration` (hours until end of month)

The response only returns a `create_time` Unix timestamp — **not** the voucher codes. The `create_time` must be used immediately to retrieve the batch (see below).

##### Retrieve vouchers
`POST /api/s/{site}/stat/voucher` with body `{ "create_time": <unix_timestamp> }`

Returns all vouchers created at or after that timestamp. Filter by `note` matching `FYYYYMMNNN_FirstName` to isolate the batch for a given bill.

Unify → Domain field mapping:

| Unify field | Domain | Notes |
|-------------|--------|-------|
| `_id` | `Voucher.unifyId` | MongoDB ObjectId |
| `code` | `Voucher.code` | 10 digits, display as `XXXXX-XXXXX` |
| `create_time` | `Voucher.createdAt` | Unix timestamp → DateTime |
| `duration` | `Voucher.duration` | Unify stores minutes; convert to hours (`/ 60`) |
| `status` | `Voucher.status` | `VALID_ONE`/`VALID_MULTI` → Valid, `USED_MULTIPLE` → Used |

##### Two-step creation flow
1. Call create → capture `create_time` from response
2. Call list with `create_time` → filter by `note` → map to `Voucher` domain objects

##### Guest device lookup
`POST /api/s/{site}/stat/guest` with `{ "within": <hours> }` — returns guest devices seen
in the given window, including their `voucher_id`. Used by the monthly usage diary task.

### Features

#### Create a bill
As a logged user I would like to create a bill for myself.
I provide the service type I want and the application executes the following steps in a single transaction:
 - Receive a bill creation command with the service type
 - Create the bill (number, date, amount snapshot)
 - Create the vouchers on Unify
 - Store the bill and vouchers
 - Return the bill with all computed information

Acceptance:
 - Bill number follows LastNumberCompute
 - Vouchers are created on Unify with the correct duration and note
 - Vouchers are stored locally with status Valid
 - The bill is always created for the authenticated user — no impersonation
 - If Unify voucher creation fails, the bill is not persisted (DB transaction rolled back)

#### List my bills
As a logged user I can see my own bills with pagination and filtering.

Acceptance:
 - Results are scoped to the authenticated user only
 - Supports offset/limit pagination
 - Filterable by date range and bill number

#### Generate voucher PDF
As a logged user I can generate a voucher PDF for a bill containing the codes and duration in a compact way.

> **Template TBD** — the PDF layout and content (beyond voucher code + duration) will be defined in a future iteration. Implementation should keep the rendering logic isolated behind a template abstraction so it can be swapped without touching the domain.

#### Voucher check
As a logged user I can get the live status of vouchers for a bill by querying Unify directly.

Acceptance:
 - Status is fetched live from Unify using the stored `unifyId` for each voucher
 - Local `Voucher.status` is updated in DB after the check
 - Returns current Unify status mapped to `VoucherStatus` for each voucher of the bill

#### Guest purchase
A visitor can buy a service without a coworking account via a public `/buy` route.

**Flow:**
1. Visitor accesses `/buy` (no auth required)
2. Selects a service from the guest-available service list
3. Optionally provides billing name and address
4. Submits → bill created in backend as the configured generic guest user
5. Redirected to `/buy/summary/:guestToken` showing the bill, vouchers, and download buttons

**Key design decisions:**
- Services must be explicitly opted-in with `is_guest_available = true`
- Bill is owned by `GUEST_USER_ID` (a generic Django `auth_user` record)
- A `guest_token` UUID is generated at creation and stored in the `portal_guest_bill` table (separate from `billjobs_bill` to avoid modifying the external app's schema). It is the only access credential for subsequent guest operations — sequential integer bill IDs are never exposed publicly
- Customer name: if provided in the form, it is prepended as the first line of `billing_address` (e.g. `"François Dupont\n12 rue de la Paix\n75001 Paris"`). Django's `generate_pdf` view renders `billing_address` verbatim in the address box, so the name appears in the invoice despite always using the generic user account
- PDF proxy for guest bills uses a shared Django superuser session (`DJANGO_SUPERUSER_USERNAME` / `DJANGO_SUPERUSER_PASSWORD`), acquired at server startup and cached in `invoice::State` (see [Internal adapters](#internal-adapters)). On 403, the session is re-acquired once and retried

**`portal_guest_bill` table** — see schema in the Postgres section above.

**Environment variables:**

| Variable | Default | Description |
|----------|---------|-------------|
| `GUEST_USER_ID` | `1` | `auth_user.id` of the generic guest account |
| `DJANGO_SUPERUSER_USERNAME` | _(empty)_ | Django superuser for guest PDF proxy |
| `DJANGO_SUPERUSER_PASSWORD` | _(empty)_ | Django superuser for guest PDF proxy |

**Guest Summary Page (`/buy/summary/:guestToken`):**
- Bill number, date, service name, amount
- Voucher cards with status (seeded from creation response)
- `↻` voucher status refresh button
- `⎙` invoice PDF download (via superuser session proxy)
- `⎙` voucher PDF download (visible only when at least one voucher is Valid)

#### Scheduled voucher sync
A background task runs on a configurable cron schedule and refreshes the status of all locally-stored `Valid` vouchers against Unify.

**Purpose:** sessions can expire or vouchers can be used without any user triggering a manual check. This task ensures the local `portal_voucher.status` column stays consistent with the Unify source of truth even without user interaction.

**Algorithm:**
1. Load all `portal_voucher` rows with `status = 'Valid'`
2. Group them by `unify_create_time` (one Unify API call per batch)
3. For each batch: call `GET /api/s/{site}/stat/voucher` with the batch's `create_time`
4. Update each voucher's local `status` from the Unify response
5. Vouchers absent from the Unify response are marked `Expired` (revoked upstream)

**Scheduling:** configured via cron expression; default runs Monday–Friday, every hour from 09:00 to 19:00 Europe/Paris time (`0 0 9-19 * * 1-5`, 6-field format with seconds). The expression is validated at startup — an invalid expression prevents the server from starting.

**Environment variable:**

| Variable | Default | Description |
|----------|---------|-------------|
| `VOUCHER_SYNC_CRON` | `0 0 9-19 * * 1-5` | 6-field cron expression (sec min hour dom month dow) for the voucher sync task, evaluated in Europe/Paris timezone |

#### Monthly voucher usage diary
A daily background task tracks which days each monthly voucher had at least one device actively connected via Unify.

**Purpose:** provide a forward-looking record of how many days a monthly voucher was actually used. The count of active days is `cardinality(active_days)` on the `portal_voucher` row — no separate aggregation needed. Non-monthly vouchers carry an empty array by default, leaving the door open to extend tracking to other types later.

**Constraint:** the diary is forward-only. Unify's guest API returns current or recent state only; days before the first task run cannot be reconstructed retroactively.

**Algorithm:**
1. Load all `portal_voucher.unify_id` values for vouchers linked to a `Monthly` service (via `billjobs_billline → portal_service WHERE kind = 'Monthly'`)
2. Call `POST /api/s/{site}/stat/guest` with `{ "within": 24 }` to get all guest devices seen in the last 24 hours
3. Filter to guests whose `voucher_id` matches one of our monthly voucher IDs
4. Group by `voucher_id`, collecting distinct MAC addresses (phone + laptop count as one voucher used)
5. For each active voucher: append today's date (Europe/Paris) to `active_days` — the update is idempotent (skips the append if the date is already present)

**Scheduling:** runs every hour from 09:00 to 19:00 Europe/Paris time by default (`0 0 9-19 * * *`). Each run queries only connections since today's midnight (not the previous 24 hours), so running multiple times per day is safe and idempotent.

**Environment variable:**

| Variable | Default | Description |
|----------|---------|-------------|
| `MONTHLY_USAGE_CRON` | `0 0 9-19 * * *` | 6-field cron expression for the monthly usage diary task, evaluated in Europe/Paris timezone |

---

## Module: `calendar`

Owns meeting room definitions and bookings, with optional two-way Google Calendar sync.

### Domain types

Room : A bookable space in the coworking site.
```typescript
type Room = {
    id: int
    name: string
    color: string  // hex color, e.g. "#3b82f6", used by the frontend calendar UI
}
```

Booking : A reservation of a `Room` for a time range.
```typescript
type Booking = {
    id: int
    roomId: int        // ref Room
    title: string
    startAt: DateTime
    endAt: DateTime
    createdBy: int | null  // ref User (auth_user.id) — null for bookings imported from Google Calendar sync
    notes: string
    createdAt: DateTime
    googleUid: string | null  // CalDAV/iCal UID, set when synced to/from Google Calendar

    // invariant: endAt > startAt
    // invariant: a room cannot have two bookings with overlapping [startAt, endAt) ranges
}
```

### References to other modules

- **`users::auth::{HasJwt, CurrentUser}`** — `calendar::State` implements `HasJwt`; the
  `create_booking` and `delete_booking` handlers use `CurrentUser` to identify the
  authenticated member (`created_by`). Room listing and iCal feeds are unauthenticated.

### Ports defined

None — `calendar` does not expose any port to other modules, and no other module
implements anything for `calendar`.

### Internal adapters

- **`calendar::caldav::CalDavClient`** — writes bookings to a Google Calendar via CalDAV
  (`PUT`/`DELETE` on `https://www.google.com/calendar/dav/{calendar_id}/events/{uid}.ics`,
  basic auth). Used by `create_booking`/`delete_booking` when
  `GOOGLE_CALDAV_ENABLED=true` and the `google_caldav_*` config is set.
- **`calendar::tasks::google_calendar_sync`** — background task that pulls a Google
  Calendar iCal feed (`GOOGLE_CALENDAR_ICAL_URL`) and inserts new events into
  `booking` (`ON CONFLICT (google_uid) DO NOTHING`), for the room configured
  via `GOOGLE_CALENDAR_ROOM_ID`. Runs once at startup and then on
  `GOOGLE_CALENDAR_SYNC_CRON` (default `0 */15 * * * *`).

### SQLite

`calendar` has its own SQLite database, apart from the billing PostgreSQL one and from
SUTOM's, so bookings never touch billing data. It is opened by `calendar::db::connect` from
`CALENDAR_DATABASE_URL` (default `sqlite:data/calendar.db`; in production
`/var/lib/coworker-portal/calendar.db`, see the systemd unit), created on first start, and
migrated from `migrations_calendar/`.

Instants are stored as RFC 3339 UTC text, so range and overlap queries compare them as
strings. `AUTOINCREMENT` keeps ids from ever being reused: a booking's id is its UID
(`booking-{id}`) in the published iCalendar feeds.

**`room`** → `Room`
| Column | Type | Notes |
|--------|------|-------|
| `id` | INTEGER PK AUTOINCREMENT | |
| `name` | TEXT | |
| `color` | TEXT | hex color, default `#3b82f6` |

**`booking`** → `Booking`
| Column | Type | Notes |
|--------|------|-------|
| `id` | INTEGER PK AUTOINCREMENT | |
| `room_id` | INTEGER | FK → `room.id`, cascade delete |
| `title` | TEXT | |
| `start_at` | TEXT | |
| `end_at` | TEXT | CHECK `end_at > start_at` |
| `created_by` | INTEGER nullable | `auth_user.id` in the main database (no foreign key across databases); null for Google-synced events |
| `notes` | TEXT | default `''` |
| `created_at` | TEXT | set by the app on insert |
| `google_uid` | TEXT nullable, unique | CalDAV/iCal event UID, used as sync key |

Indexes: `(room_id, start_at, end_at)` and `(start_at, end_at)` for range/overlap queries.

#### Move from PostgreSQL

Rooms and bookings used to live in the shared PostgreSQL database (`portal_room`,
`portal_room_booking`, migrations `0010`, `0011`, `0018`). At startup,
`calendar::legacy_import` copies them once, ids included, into the SQLite database while it
has no rooms yet, in a single transaction. The old tables and migrations are kept for now;
once every environment has moved, a PostgreSQL migration can drop the tables and
`legacy_import` can go. Rooms then need seeding by a `migrations_calendar/` migration, since
they are only created by the old PostgreSQL migrations today.

### Features

#### List rooms and calendar feeds
- `GET /rooms` — list all rooms (`id`, `name`, `color`)
- `GET /rooms/{id}/calendar.ics` — iCalendar feed of all bookings for one room
- `GET /calendar.ics` — iCalendar feed of all bookings across all rooms, with the room
  name prefixed in each event summary

Both feeds set `Last-Modified` from the most recent `created_at` among included bookings.

#### Bookings
- `GET /bookings?start=&end=` — list bookings overlapping a time range
- `POST /bookings` (auth required) — create a booking:
  - rejects `end_at <= start_at`
  - rejects if the room doesn't exist
  - rejects with `409 Conflict` if the room already has an overlapping booking
  - if Google CalDAV sync is enabled, creates a matching event on the configured Google
    Calendar and stores its UID as `google_uid`
- `DELETE /bookings/{id}` (auth required) — delete a booking; if it has a `google_uid` and
  CalDAV sync is enabled, also deletes the corresponding Google Calendar event

**Environment variables:**

| Variable | Default | Description |
|----------|---------|-------------|
| `GOOGLE_CALENDAR_ICAL_URL` | _(unset)_ | iCal feed URL to sync from; sync task disabled if unset |
| `GOOGLE_CALENDAR_SYNC_CRON` | `0 */15 * * * *` | 6-field cron expression for the iCal sync task |
| `CALENDAR_DATABASE_URL` | `sqlite:data/calendar.db` | the calendar's own SQLite database |
| `GOOGLE_CALENDAR_ROOM_ID` | `1` | `room.id` that synced events are attached to |
| `GOOGLE_CALDAV_ENABLED` | `false` | enable two-way sync of bookings created in this app to Google Calendar |
| `GOOGLE_CALDAV_EMAIL` | _(unset)_ | Google account email for CalDAV basic auth |
| `GOOGLE_CALDAV_PASSWORD` | _(unset)_ | Google account app password for CalDAV basic auth |
| `GOOGLE_CALDAV_CALENDAR_ID` | _(unset)_ | target Google Calendar ID |

---

## Module: `sutom`

A daily French word-guessing game for members, based on the public
[SUTOM](https://sutom.nocle.fr) instance. Every member plays the same word as the public
site each day. Scores are shared between members through a per-day scoreboard and a
monthly leaderboard.

### Domain types

DailyWord : The puzzle of one day, mirrored from the source site and cached locally.
```typescript
type DailyWord = {
    gameDate: Date         // Europe/Paris calendar day — the identity of the puzzle
    word: string           // cleaned target word (uppercase, no accents), e.g. "BLOUSON"
    puzzleNumber: int      // the source site's "SUTOM #N" numbering, see PuzzleNumber below
    par: int | null        // ceil(avg(score)) of the day's finished attempts, frozen once computed

    // invariant: word is stored already cleaned (see Word normalization)
    // invariant: puzzleNumber = (gameDate - 2022-01-08) + 1
    // invariant: once set, par never changes, even if more players catch up on that day later
}
```

Dictionary : The guessable words for one word shape. It is not stored in the database: it
is shared by every day with the same length and first letter, so it lives in an in-memory
cache (see [Dictionary cache](#dictionary-cache)).
```typescript
type Dictionary = {
    length: int        // cache key, with firstLetter
    firstLetter: char
    words: [string]    // cleaned words; a guess is valid only if it is in this list
}
```

Attempt : One member's game for one day.
```typescript
type Attempt = {
    userId: int          // ref User (auth_user.id)
    gameDate: Date       // ref DailyWord
    guesses: [string]    // ordered, cleaned guesses submitted so far
    score: int | null    // null = in progress; 1..6 = solved in N guesses; 7 = failed (FAILED_SCORE)
    startedAt: DateTime | null  // time of the first submission; null for attempts begun before it was tracked
    updatedAt: DateTime  // time of the last submission — the completion time once score is set

    // invariant: one attempt per (userId, gameDate)
    // invariant: guesses.length <= MAX_ATTEMPTS (6)
    // invariant: every guess has the target's length, starts with its first letter and is in the Dictionary for that shape
    // invariant: once score is set the attempt is finished and immutable
}
```

LetterStatus : Feedback for one letter of a guess.
```typescript
type LetterStatus = "correct" | "present" | "absent"
```

Constants:

| Name | Value | Meaning |
|------|-------|---------|
| `MAX_ATTEMPTS` | `6` | guesses allowed per day |
| `FAILED_SCORE` | `7` | score recorded when all attempts are used without finding the word |
| `HISTORY_WINDOW_DAYS` | `30` | playable window, today included |
| `FAST_FINISH_SECS` | `60` | under this time between the first guess and solving it, the speed bonus applies |

### References to other modules

- **`users::auth::{HasJwt, CurrentUser}`** — `sutom::State` implements `HasJwt`. Every
  sutom route requires authentication and uses `CurrentUser` to identify the player.

### Ports defined

- **`ports::PlayerDirectory`** — players' first and last names by id, for the scoreboard
  and leaderboard, since the SUTOM database only knows players by id. Implemented by
  `users::adapters::PgPlayerDirectory` (`SELECT … FROM auth_user WHERE id = ANY($1)`).

### Internal adapters

- **`sutom::source`** — HTTP client for the source site (`https://sutom.nocle.fr`), see
  [Edges](#edges-1).
- **`sutom::dictionary::DictionaryCache`** — in-memory dictionary cache held in
  `sutom::State`, see [Dictionary cache](#dictionary-cache).
- **`sutom::tasks::refresh`** — nightly background task, see
  [Nightly refresh](#nightly-refresh).

### Business rules

#### Word normalization
`clean_word` mirrors the source site's `nettoyerMot`: trims, removes whitespace, removes
diacritics (`é → E`, `ç → C`, `œ → O`, `æ → A`, …) and uppercases. It is applied to the
word of the day, to every entry of the dictionary, and to every submitted guess before
validation, so comparisons are always between cleaned words.

#### Puzzle number
`puzzle_number(date) = (date - 2022-01-08).days + 1`, matching the source site's
`numeroGrille` (e.g. 2026-09-21 → `SUTOM #1718`).

#### Guess validation
A guess is rejected (`400`) with the source site's own messages, in this order:
1. wrong length → *"Le mot proposé n'a pas la bonne longueur."*
2. different first letter → *"Le mot proposé doit commencer par la même lettre que le mot recherché."*
3. not in the day's `Dictionary` → *"Ce mot n'est pas dans notre dictionnaire."*

#### Letter scoring
`score_guess` mirrors the source site's `analyserMot`:
1. Letters at the right position are `correct`, and don't count toward the remaining letters.
2. The remaining target letters are counted.
3. From left to right, each other guess letter is `present` while the target still has an
   unused copy of that letter, and `absent` otherwise.

So a repeated letter is never marked `present` more times than it appears (unmatched) in the target.

#### Attempt score
- solved at guess *N* → `score = N` (1..6)
- 6 guesses without the word → `score = FAILED_SCORE` (7)
- otherwise → `score = null` (in progress)

#### Par
The par of a day is `ceil(avg(score))` over the day's finished attempts. Failed attempts
count as 7.
- **Frozen par**: computed by the nightly task for *yesterday* and written only if
  `par IS NULL`. It never changes after that.
- **Effective par**: what the API shows. It is the frozen par when set. Otherwise it is a
  live estimate from the attempts finished so far, which changes as more players finish.
  It is `null` if nobody has finished the day yet.

#### Leaderboard points
Stableford-like points for one finished attempt, given the day's `par`:

```
if score == FAILED_SCORE:   points = 0          // never any bonus for a failed attempt
else:
    diff    = par - score
    divisor = score > par ? 2 : 1               // over par costs less than under par earns
    points  = 3 + diff / divisor
            + (firstToFinish ? 0.5 : 0)
            + (fast ? 0.5 : 0)
    points *= daysLate == 0 ? 1 : daysLate == 1 ? 0.75 : 0.5   // bonuses included
```

- **First to finish**: the finished attempt with the earliest `updatedAt` for that day, win
  or lose. A failed first finisher still gets 0 points.
- **Fast**: solved less than `FAST_FINISH_SECS` after `startedAt` (the first guess), so a
  first-guess win always qualifies. Never true without a `startedAt`.
- **Days late**: Paris-local days between `gameDate` and `updatedAt` (0 = on the day).

Examples (par 4): score 4 → 3, score 1 → 6, score 6 → 2, score 4 first → 3.5,
score 4 fast → 3.5, score 4 next day → 2.25, score 4 two days late → 1.5,
score 4 first + next day → 2.625.

#### Monthly ranking
Players are ranked over one calendar month by total points, then by the lowest average
`score` over the days they finished (days not played don't count; a failure counts as 7).
Only games on that month's grids **finished before the month ended** (midnight, Paris
time, on the 1st of the next month) count: a later catch-up still earns its day's points
on the scoreboard, but never counts toward any month's ranking.
Days before the competition start (2026-09-23) never count. Days whose par isn't frozen
yet (e.g. today) use the effective par. Ties left after the average go to the player
with more games played, then to the lower user id, so the order is always the same.

#### Month freeze
Once a month from October 2026 on is over, its whole ranking is frozen once in
`month_ranking` by the nightly task (and at startup, for any month still
missing). Its first line is the month's winner, who earns a ⭐. A month nobody played
has nothing to freeze.

A player's **stars** belong to the player, not to a month: they are the number of frozen
months the player won, so any ranking (past or current) shows the stars held today.

### SQLite

`sutom` has its own SQLite database, apart from the billing PostgreSQL one, so the game
never touches billing data. It is opened by `sutom::db::connect` from `SUTOM_DATABASE_URL`
(default `sqlite:data/sutom.db`; in production `/var/lib/coworker-portal/sutom.db`, see the
systemd unit), created on first start, and migrated from `migrations_sutom/` — separate
from the PostgreSQL `migrations/`.

Players are `auth_user` ids from the main database. They can't be referenced across
databases, so there is no foreign key: names come from the `PlayerDirectory` port, and the
games of a player whose account is gone are simply no longer shown.

Dates are stored as `YYYY-MM-DD` text and instants as RFC 3339 UTC text, so both compare
correctly as strings; lists are JSON text.

**`word`** → `DailyWord`
| Column | Type | Notes |
|--------|------|-------|
| `game_date` | TEXT PK | Europe/Paris day |
| `word` | TEXT | cleaned word of the day |
| `puzzle_number` | INTEGER NOT NULL | source site numbering |
| `par` | INTEGER nullable | frozen par, set once by the nightly task |

**`attempt`** → `Attempt`
| Column | Type | Notes |
|--------|------|-------|
| `user_id` | INTEGER | `auth_user.id` in the main database |
| `game_date` | TEXT | FK → `word.game_date`, cascade delete |
| `guesses` | TEXT | JSON array, default `'[]'` |
| `score` | INTEGER nullable | null while in progress |
| `possible_counts` | TEXT nullable | JSON array, words still possible at each guess, set when the game ends |
| `started_at` | TEXT nullable | set on the first submission, never updated |
| `updated_at` | TEXT | refreshed on each submission |

Primary key: `(user_id, game_date)`.

**`month_ranking`**
| Column | Type | Notes |
|--------|------|-------|
| `month` | TEXT | first day of the month |
| `user_id` | INTEGER | `auth_user.id` in the main database |
| `rank` | INTEGER | 1 = winner of the month |
| `points` | REAL | |
| `games_played` | INTEGER | |
| `avg_guesses` | REAL | |

Primary key: `(month, user_id)`.

#### Move from PostgreSQL

SUTOM data used to live in the shared PostgreSQL database (`portal_sutom_word`,
`portal_sutom_attempt`, `portal_sutom_month_ranking`, migrations `0016`–`0022`). It was
copied once into the SQLite database at startup, then the PostgreSQL tables were dropped by
migration `0023`. The old migration files stay: sqlx refuses to start if an applied
migration file disappears.

### Edges

#### SUTOM source site
Base URL `https://sutom.nocle.fr`, public instance game id
`34ccc522-c264-4e51-b293-fd5bd60ef7aa` (from `js/instanceConfiguration.js`).

- **Word of the day** — `GET /mots/{base64("{gameId}-{YYYY-MM-DD}")}.txt`, reproducing
  `Dictionnaire.getNomFichier`. The body is the raw word, then cleaned. A non-2xx
  response means the word isn't published yet.
- **Dictionary** — `GET /js/mots/listeMotsProposables.{length}.{FIRST_LETTER}.js`, an AMD
  module. The quoted entries of `ListeMotsProposables.Dictionnaire = [...]` are
  extracted and cleaned. Every valid guess shares the target's length and first letter,
  so this one list is enough to validate a whole day.

Requests use the `coworker-portal-sutom/1.0` user agent. Source failures are returned as
`AppError::External`.

### Features

All routes are mounted under `/api` and require authentication. Endpoints that take a
`{date}` reject dates outside the playable window (future dates, or older than 30
days) with `400` *"Cette date n'est pas jouable."*

#### Lazy word caching
`ensure_daily_word(date)` returns the stored `DailyWord`. If it isn't stored yet, it
fetches the word from the source site, upserts it, and returns it. Every route that needs
the day's word goes through it, so a day becomes playable even if the nightly task failed.

#### Dictionary cache
`possible_words(word)` returns the dictionary for the word's length and first letter from
`DictionaryCache`, an in-memory map keyed by `(length, firstLetter)`:
- **miss** → fetched from the source site, stored, returned
- **hit** → returned, and its last-hit time is refreshed
- **eviction** → time-to-idle (`moka` `time_to_idle`): an entry not read for `SUTOM_DICTIONARY_TTL_SECS` is
  dropped. Concurrent misses on the same key share one fetch; failed fetches are not cached.

The cache is per process and starts empty on restart. It is used by the day routes (for
`possible_words` in the response) and by guess validation.

| Variable | Default | Description |
|----------|---------|-------------|
| `SUTOM_DICTIONARY_TTL_SECS` | `86400` | seconds a dictionary stays cached without being read |

#### Play a day
- `GET /sutom/today` — today's puzzle (Paris time) and the caller's progress.
- `GET /sutom/day/{date}` — same for a past day within the window.

Both return `date`, `puzzle_number`, `word`, `possible_words`, the effective `par`,
`my_guesses` and `my_score`. The target word is sent to the client, which computes
letter feedback locally, so this is a trust-based game.

#### Submit guesses
- `PUT /sutom/day/{date}/attempt` with `{ guesses: [string] }` — replaces the caller's
  full list of guesses for that day:
  - rejects more than `MAX_ATTEMPTS` guesses
  - rejects if the caller's attempt for that day is already finished
  - cleans and validates every guess (see [Guess validation](#guess-validation))
  - recomputes `score` and upserts the attempt
  - returns `{ score }`

#### Day scoreboard
- `GET /sutom/day/{date}/scoreboard` — every player who has submitted at least one guess
  that day. Finished players come first, by fewest guesses, then most points, then
  earliest finish; unfinished ones follow by first name. Each entry has `finished`,
  `revealed`, `first_to_finish`, `fast`, `days_late`, `score`, `points` (computed with the
  effective par) and, when revealed, the per-guess `sequence` of `LetterStatus`. See
  [Result visibility](#result-visibility).

#### Leaderboard
- `GET /sutom/leaderboard?month=YYYY-MM` — the [monthly ranking](#monthly-ranking) for
  that month (default: the current one). A month that is over (`is_final`) is served
  from its [frozen ranking](#month-freeze); the current one is computed on each call.
  Each entry has `points`, `games_played`, `avg_guesses` and `stars` (months won to
  date).

#### History
- `GET /sutom/history` — every stored day in the window (most recent first), with its
  `puzzle_number` and the caller's `my_score` (null if not played or unfinished).

#### Nightly refresh
Background task, run in Europe/Paris time:
1. Freeze yesterday's par (no-op if already set or nobody finished).
2. Freeze the ranking of every completed month not frozen yet (also run once at startup).
3. Warm today's word with `ensure_daily_word(today)`, then its dictionary in the cache.

Failures are logged and do not stop the scheduler. The cron expression is validated at
startup, and an invalid one stops the server from starting.

**Environment variable:**

| Variable | Default | Description |
|----------|---------|-------------|
| `SUTOM_REFRESH_CRON` | `0 5 0 * * *` | 6-field cron expression for the nightly refresh (00:05 Paris), evaluated in Europe/Paris timezone |

---

## Module: `lunch`

Pause-déj: the places where members usually have lunch around the coworking, their
ratings, and who means to go where today. Page `/pause-dej`.

### Domain types

Place : Somewhere to have lunch.
```typescript
type Place = {
    id: int
    name: string           // 1..80 chars
    cuisine: string        // free text ("Burgers", "Libanais"...), may be empty; suggestions come from the types in use
    address: string        // may be empty
    mapsUrl: string | null // the place's Google Maps page, http(s) only
    openDays: Weekday[]    // at least one; stored as a bit mask (Mon = 1 … Fri = 16)
    underTenEuros: boolean // one can have lunch there for less than 10 €
    veggieFriendly: boolean // vegetarians find something good to eat there
    phone: string | null   // to call the place (order ahead), as typed in: digits, spaces, + . - ( ), at least 6 digits
    description: string    // a few words written by members, may be empty; at most 500 chars
    isGamelle: boolean     // the one "J'ai ma gamelle" entry, for those who brought their lunch
    createdBy: int | null  // ref User (auth_user.id); null for seeded places
    updatedBy: int | null

    // invariant: exactly one place has isGamelle, seeded by migration; it is open every day
    //            and can't be rated, changed or deleted
}

type Weekday = "mon" | "tue" | "wed" | "thu" | "fri"
```

Rating : A member's rating of a place.
```typescript
type Rating = {
    placeId: int   // ref Place, cascade delete
    userId: int    // ref User (auth_user.id)
    stars: int     // 1..5

    // invariant: one rating per (placeId, userId)
}
```

Intention : Where a member means to have lunch on a day.
```typescript
type Intention = {
    userId: int    // ref User (auth_user.id)
    lunchDate: Date  // Europe/Paris day; only ever set for today
    placeId: int   // ref Place, cascade delete

    // invariant: one intention per (userId, lunchDate): a new choice replaces the earlier one
}
```

### References to other modules

- **`users::auth::{HasJwt, CurrentUser}`** — `lunch::State` implements `HasJwt`. Every
  route requires authentication. Any member can create, change or delete any place
  (it's an association: everyone keeps the list up to date).

### Ports defined

- **`ports::MemberDirectory`** — members' first and last names by id, to show who goes
  where, since the lunch database only knows members by id. Implemented by
  `users::adapters::PgMemberDirectory` (`SELECT … FROM auth_user WHERE id = ANY($1)`).

### SQLite

`lunch` has its own SQLite database, apart from the billing PostgreSQL one, so it never
touches billing data. It is opened by `lunch::db::connect` from `LUNCH_DATABASE_URL`
(default `sqlite:data/lunch.db`; in production `/var/lib/coworker-portal/lunch.db`, see the
systemd unit), created on first start, and migrated from `migrations_lunch/`.
`0002_seed.sql` adds the gamelle entry and the usual places, `0003` the `under_ten_euros`
column and more places, `0004` their Maps links and details, `0005` the `phone` column with the places' numbers, `0006` the `description` and `veggie_friendly` columns.

**`place`** → `Place` (`open_days` INTEGER bit mask, `is_gamelle` unique when 1)
**`rating`** → `Rating`, primary key `(place_id, user_id)`
**`intention`** → `Intention`, primary key `(user_id, lunch_date)`

### Features

All routes are mounted under `/api` and require authentication.

| Method | Route | Description |
|---|---|---|
| GET | `/lunch/today` | Every place (gamelle first) with average rating, count, the member's own rating, whether it is open today, and who goes there today; the cuisines in use; the member's choice for today |
| POST | `/lunch/places` | Create a place |
| PUT | `/lunch/places/{id}` | Change a place (`400` for the gamelle) |
| DELETE | `/lunch/places/{id}` | Delete a place, its ratings and intentions (`400` for the gamelle) |
| PUT | `/lunch/places/{id}/rating` | `{ stars: 1..5 \| null }` (`400` for the gamelle) |
| PUT | `/lunch/today/intention` | `{ place_id \| null }`, today (Paris time) only |

Sorting (rating, today's goers, name) and filtering (open today, under 10 €, veggie-friendly, cuisines) are
done by the page; weekends show every place. Each card shows an icon picked from the
cuisine's free text by keywords (`frontend/src/lib/cuisineIcons.ts`, Font Awesome Free).
