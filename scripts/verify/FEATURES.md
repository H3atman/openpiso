# Feature map

Which areas have a script in `scripts/verify/`. What passed, when and at which sha is in `openpiso-run.sh proven`; a script with no passing record there is unproven.

| Area | Entry point | Needs | Script |
| --- | --- | --- | --- |
| Coin insert to a guest PC | `POST :3210/api/coin-events` | registered PC | `coin-insert.sh` |
| Owner first-run setup | `POST :8080/web-admin/setup` | fresh database | `coin-insert.sh` |
| Register a PC | `POST :8080/web-admin/pcs` | owner session | `coin-insert.sh` |
| Owner transactions list | `GET :8080/web-admin/transactions` | owner session | `coin-insert.sh` |
| Live SQLite read-back | `sqlite3 -readonly` on the run database | Admin up | `coin-insert.sh` |
| Report summary Coin/Voucher split, Monday week labels | `POST :8080/web-admin/reports/summary` | owner session; the `sales-collections.sh` setup (coins on two PCs, sold voucher, redeemed batch card, Rejection Credit) | `sales-collections.sh` `split` |
| Dashboard today = report Today | `GET :8080/web-admin/dashboard`, `/web-admin/today` | same setup | `sales-collections.sh` `dashboard` |
| Sales Report date range (inclusive, week over a range, refusals) | `POST :8080/web-admin/reports/summary` with `from_date`/`to_date` | same setup | `sales-collections.sh` `range` |
| Ranged per-PC sales (split, unassigned row, sums to Cash Revenue) | `POST :8080/web-admin/reports/pc-sales` | same setup | `sales-collections.sh` `pc-sales` |
| Cash Collection (Cash on hand, Collect per kind, refused at ₱0, concurrent Collect) | `GET :8080/web-admin/cash-on-hand`, `POST :8080/web-admin/cash-collections` | same setup | `sales-collections.sh` `collect` |
| Owner screens: Reports page and Dashboard figures, per-PC rows, Cash on hand | `/admin/reports`, `/admin/dashboard` in a headless browser | owner session; same setup | `sales-collections.sh` `screens` (`shot.ts`) |
| Reseller records: create, edit, archive, refusals, Audit Log | `GET`/`POST :8080/web-admin/resellers`, `PUT /web-admin/resellers/{id}`, `POST /web-admin/resellers/{id}/archive` | owner session; the `resellers.sh` setup (two active Resellers, one archived) | `resellers.sh` `records` |
| Owner screens: Resellers page, batch form Reseller fields, batch list and detail | `/admin/resellers`, `/admin/vouchers` Batches tab in a headless browser (desktop width only: `shot.ts` fixes 1280 px) | owner session; same setup (plus one SHOW reseller batch) | `resellers.sh` `screens` (`shot.ts`) |
| Reseller Price on a Voucher Batch: mint, refusals, Face Value kept | `POST`/`GET :8080/web-admin/voucher-batches`, `GET /web-admin/voucher-batches/{id}` | owner session; same setup | `resellers.sh` `mint` |
| Reseller card sales: Reseller Price into Voucher Sales and reports | `POST :3210/api/vouchers/redeem`, `POST :8080/web-admin/reports/{summary,pc-sales,pc,account}`, `GET /web-admin/today` | owner session; same setup plus two PCs and two signed-up accounts | `resellers.sh` `sales` |
| Reseller Uncollected and the Voucher Cash split, with screens | `GET :8080/web-admin/resellers`, `GET /web-admin/cash-on-hand`, `POST /web-admin/cash-collections`, `/admin/resellers`, `/admin/reports` | owner session; the `resellers.sh` setup (which collects voucher cash before its first reseller batch) | `resellers.sh` `split` (`shot.ts`) |
| Voided reseller batch and expired reseller card | `POST :8080/web-admin/voucher-batches/{id}/void`, `POST :3210/api/vouchers/redeem` | owner session; `run --clock` for the expiry half (prints SKIP without one) | `resellers.sh` `void-expiry` |
| Reseller Collection: partial payment, cap, history | `POST :8080/web-admin/cash-collections` (`kind: reseller`), `GET /web-admin/resellers/{id}/collections`, `/admin/resellers` | owner session; the `resellers.sh` setup | `resellers.sh` `collect` (`shot.ts`) |
| Archived Reseller: refused on a new batch, cards redeem, payment recorded | `POST :8080/web-admin/resellers/{id}/archive`, `POST /web-admin/cash-collections`, `/admin/resellers` | owner session | `resellers.sh` `archive` (`shot.ts`) |
| Sales on the right business day, Monday week and per-PC range across a New Year | `POST :3210/api/coin-events` under `run --clock`, `POST :8080/web-admin/reports/summary`, `/web-admin/reports/pc-sales` | owner session; `--clock` | `sales-calendar.sh` |
| Client Update: named version, payload served, withdrawn by guest time or sign-in | `POST :3210/api/guard/state`, `GET /api/client-update/installer{,.sig}` | `$OPENPISO_CLIENT_PAYLOAD_DIR` (set per run); stand-in installers from `fake-client-installer.ts` | `client-update.sh` |
| Client heartbeat, Pending PC approval | `POST :3210/api/identity/heartbeat`, `POST :8080/web-admin/pcs/pending/approve` | `X-OpenPiso-Mac` header (a proxy for the Client); distinct loopback source IPs via `curl --interface 127.0.0.N` | `client-version.sh` |
| Client version in the PC list: reported version, differs mark, stays rentable, mark clears; keepalive leaves it | `GET :8080/web-admin/dashboard`, `GET :3210/api/pcs/{id}`, `/admin/dashboard` | owner session; two approved PCs and one silent | `client-version.sh` (`shot.ts`) |
| Last Client Update failed in the PC list: Guard Poll field stored, mark only for the Admin's version while the version differs, cleared by a poll without it | `POST :3210/api/guard/state`, `GET :3210/api/pcs/{id}`, `GET :8080/web-admin/dashboard`, `/admin/dashboard` | owner session; one approved PC on 0.0.1 | `client-update-failed.sh` (`shot.ts`) |
| Accounts, transfers, points, vouchers, wheel, promo, attendance | `:3210/api/accounts/*` and peers | account bearer token | none: no script yet |
| Owner settings, shop hours, economy, reports, audit, manual adjustment | `:8080/web-admin/*` | owner session | none: no script yet |
| Coin from a real device id | `POST :3210/api/coin-events` with `signature` | a `coin_devices` row, which no HTTP route creates | none: needs a row inserted by hand |
| Kiosk selection and `coin/simulate` | Tauri commands | webview IPC | none: out of reach of the helper |
| App Update, Telegram | `:8080/web-admin/update`, `/telegram/*` | network; Telegram bot token | none: the sandbox has no network |
| Client app | `apps/client` | display, Admin reachable | none: the helper starts the Admin only |

`sales-collections.sh` is the model for a multi-area script (named sections over one shared setup); `coin-insert.sh` for a single flow.

## Gaps

Things a run had to fake.

- No HTTP route writes `coin_batch_rejected`: Rejection Credit setup inserts that row by hand.
- `shot.ts` renders at a fixed 1280 px width, so owner pages are never screenshotted at phone width.
- `shot.ts` cannot type into a field, so the Record payment dialog is driven only at its pre-filled full amount; partial payments and notes go through the API.
- The kiosk page is never rendered or observed (the webview renders to Xvfb unseen; the page is blank without the Vite dev server).
- `client-update.sh` serves stand-in installers (a minimal PE holding only the version resource), not a real NSIS Client installer, and a random signature; the Guard's side is not exercised.
