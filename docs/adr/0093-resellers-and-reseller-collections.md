# ADR-0093: Resellers, Reseller Price and Reseller Collections

- Status: Accepted
- Date: 2026-11-30
- Deciders: shop owner (product)
- Amends: [ADR-0091](0091-cash-collection-records-custody-not-revenue.md)'s "partial collections do not exist" and "owner-entered amount" rejection, for Reseller Collections only. [ADR-0040](0040-voucher-batch.md)'s single per-card cash amount, by adding a second one. Everything else in both stands.
- Relates to: [ADR-0014](0014-reporting-model.md), [ADR-0024](0024-web-admin-sole-owner-surface.md)

## Context

The owner sells Voucher Batches in bulk to resellers below the printed price (a ₱25 card for ₱15); the reseller sells at the printed price and keeps the difference. The books recorded ₱25 per card, and the only collection was "take everything", which cannot describe a reseller paying in instalments.

## Decision

- **A Reseller is an owner-kept record** (name, optional note), not an Account. It is archived, never deleted, with or without batches. Archiving only removes it from the batch picker. The `resellers` table joins the Vouchers Backup Set beside `voucher_batches`; there is no eighth set, because restore requires exactly the existing seven.
- **A Voucher Batch may carry a Reseller Price** per card: greater than zero, no more than the Face Value, uniform, and fixed at mint together with the Reseller it names. A Reseller Price requires a Reseller. Single vouchers have neither.
- **The Face Value stays the card's price**: printed, exported, and the basis for points. The Reseller Price replaces it only as the amount the card adds to Voucher Sales.
- **Recognition is unchanged**: a reseller card counts as Voucher Sales when it is redeemed (ADR-0040), on that day and at that PC. The Reseller owes only for redeemed cards.
- **Reseller Uncollected** = Voucher Sales from that Reseller's redeemed cards minus that Reseller's collections. It is held by the Reseller, so it is excluded from Voucher Cash Uncollected, which now covers only Voucher Sales made without a Reseller.
- **A Reseller Collection is a third kind of Cash Collection** and the only one with an owner-entered amount: greater than zero, no more than that Reseller's Reseller Uncollected (checked by the server inside the transaction), with an optional note. Coin Box and Voucher Cash Collections keep the ADR-0091 rule: everything, system-computed.
- **No undo and no editing**, as in ADR-0091. An amount entered too low is fixed by another collection; one entered too high is bounded by the cap and absorbed as more cards are redeemed.
- **The owner can read back each Reseller's collections** with their notes. Coin Box and Voucher Cash Collections stay Audit Log only.
- **Existing batches are not converted.** Reseller and Reseller Price cannot be assigned after mint.

## Planned follow-up

A Reseller may be linked to at most one Account, and an Account to at most one Reseller; the owner sets the link, and deleting the Account clears it. A linked Account sees a Reseller report in the Client at a shop PC: cards redeemed, Face Value total, the amount to remit, and the last 10 redeemed cards with both amounts, the redeeming Account's username, the voucher code and the redemption time. This is the first customer surface to show another Account's username and shop money; both are accepted because the Reseller sold those cards.

## Consequences

- Voiding a reseller batch means its unredeemed cards are never owed.
- A reseller card that expires unredeemed is never owed either, even if the Reseller already sold it. The owner sets the expiry at mint. An expired card keeps the status `active`, so counts of outstanding cards must check expiry, not status alone.
- The per-Account and per-PC reports sum the same revenue rows, so a customer who paid a Reseller the Face Value shows the Reseller Price as Cash Revenue on their Account report. Cash Revenue is the owner's revenue, not what the customer paid.
- Two Cash Collection kinds now draw on Voucher Sales (Voucher Cash and Reseller), so "each kind collects exactly one sales kind" no longer holds, and the collect call's body is no longer the kind alone.
- An owner-typed number now moves a custody figure. It cannot exceed what the system computed as owed, and it never changes Voucher Sales or Cash Revenue.
- Voucher Sales no longer means cash the owner already holds: reseller cards are recognised before the Reseller pays.

### Rejected

- **Recognising the whole lot at mint:** the Reseller pays for redeemed cards only.
- **Lowering the batch's cash amount to the Reseller Price:** the card would print the wrong price and points would follow the wrong amount.
- **Partial collection of counter or coin box cash:** the owner holds that cash, so "everything" is still exact.
- **Requiring an Account for every Reseller:** many never log in at a shop PC.
- **A browser login for Resellers:** `:8080` is the sole owner surface (ADR-0024); a customer web surface is a separate decision.
- **Assigning a Reseller to an existing batch:** a batch's money terms are immutable.
