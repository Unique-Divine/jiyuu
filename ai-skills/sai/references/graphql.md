# Sai Keeper GraphQL queries

Use this reference for indexed, app-facing Sai data: perp positions and
history, SLP Vault history, Oracle prices, referral analytics, and live
subscriptions. For live protocol state or contract-owned values, use
[`contracts.md`](contracts.md) instead.

## Source and endpoints

The deployed schema is the authority. Read it with a GraphQL introspection
query or in the playground at the host root. The endpoint path is `/query`.

| Network | HTTP | WebSocket |
| --- | --- | --- |
| Mainnet | `https://sai-keeper.nibiru.fi/query` | `wss://sai-keeper.nibiru.fi/query` |
| Testnet2 | `https://sai-keeper.testnet-2.nibiru.fi/query` | `wss://sai-keeper.testnet-2.nibiru.fi/query` |

Verify a field against the deployment you query. Mainnet and Testnet2 can
run different Keeper versions.

## Query domains

The root `Query` type exposes domain objects: `oracle`, `perp`, `lp`,
`referral`, `appVersion`, `saiPoints`, `explorer`, `teller`, `userIntents`, and
`oneClickTrading`. Scope fields under their domain rather than querying them at
the root.

| Domain | Key fields | Notes |
| --- | --- | --- |
| `perp` | `trade`, `trades`, `tradeHistory`, `borrowing`, `borrowings`, `statsUserPortfolio`, `traderFeeTierProgress` | Indexed trades, market borrowing state, and portfolio/fee-tier summaries. `trades(where:)` requires a trader address. |
| `lp` | `vaults`, `depositHistory`, `withdrawRequests`, `vaultStats`, `epochDurationDays` | Indexed vault and LP history; not a replacement for live vault accounting. |
| `oracle` | `tokens`, `token`, `tokenPricesUsd` | App-indexed token metadata and prices. Use `lastUpdatedBlock` to assess freshness. |
| `referral` | `referralCodes`, `referralRedemption`, `referralRedemptionTrader`, `refVolumes`, `refRevenues`, `refClaims`, `referralStats` | Historical referral data keyed by referrer, code, or trader. |

There is no GraphQL `fee` root domain or fields such as `feeTransactions` in
the current schema. For fee details, use Perp trade history fields such as
`openingFeeUsd` and `closingFeeUsd`, contract fee queries, or database
references as appropriate. The history fee fields are totals for the whole
trade and repeat on each of its rows, so count them once per trade.

## Filters, order, and units

- Perp query field `trades` uses `PerpTradesFilter`, whose required `trader`
  field can be narrowed by `perpMarketId`, `perpCollateralId`, and `isOpen`.
- Perp query field `tradeHistory` uses `PerpTradeHistoryFilter`, whose required
  `trader` field returns the trader's indexed mutations.
- Lists accept their schema-defined `order_by`, `order_desc`, `limit`, and
  `offset` arguments. Do not assume that an order enum applies to another
  domain. On `trades` and `tradeHistory`, a `limit` of 120 or more returns 100
  rows. `borrowings` currently ignores its arguments and returns every visible
  market.
- `trades(where: { isOpen: true })` also returns pending limit and stop orders.
  A position has `tradeType: trade`. `state` is null for pending orders and
  closed trades.
- `state.positionValue` is the equity left after PnL and fees, not collateral
  times leverage. `feesPerHourLong` and `feesPerHourShort` are estimates that
  can read lower than what accrues; use `state.borrowingFeeCollateral` for what
  a position owes.
- `grossPricePnl*` is price PnL before opening, closing, and borrowing fees. It
  replaces the deprecated `realizedPnl*` fields.
- Many contract-sized values are GraphQL `Int` base units, including Perp trade
  collateral and open interest. Exceptions are deliberate: table `Balance`
  exposes `amount` as a string, and USD/price/percentage fields commonly use
  GraphQL `Float`.
- GraphQL type `Token` does not expose decimal metadata. Table `Balance` includes
  `token_info.decimals` when a wallet or Sai balance subscription is relevant.

## Subscriptions

The current `Subscription` type provides exactly these fields:

| Field | Required filter or arguments |
| --- | --- |
| `tokenPricesUsd` | Optional `SubTokenPriceUsdFilter` (`tokenId`) |
| `perpTrades` | `SubPerpTradesFilter!` (`trader`) |
| `perpTradeHistory` | `SubPerpTradeHistoryFilter!` (`trader`) |
| `perpBorrowings` | None |
| `perpBorrowing` | `marketId`, `collateralId` |
| `lpVaults` | None |
| `lpDepositHistory` | `SubLpDepositHistoryFilter!` (`depositor`, `vault`) |
| `lpWithdrawRequests` | `SubLpWithdrawRequestsFilter!` (`depositor`, `vault`) |
| `userBalances` | `SubUserBalancesFilter!` (`user`) |
| `userInfo` | `SubUserFilter!` (`user`) |
| `userIntents` | `SubUserIntentsFilter!` (`user`, optional `limit`) |

No `lpDeposits` subscription exists in the current schema. For a user’s vault
state, query the LP history/request fields or read live contract state according
to the fact being requested.

## Example queries

```graphql
query OpenTrades($trader: String!) {
  perp {
    trades(where: { trader: $trader, isOpen: true }) {
      id
      tradeType
      collateralAmount
      leverage
      isLong
      state { positionValue liquidationPrice }
    }
  }
}
```

```graphql
query ReferralHistory($referrer: String!) {
  referral {
    referralCodes(referrer: $referrer) { code active uniqueTraders volumeUSD }
    referralRedemption(referrer: $referrer) { trader code active block { block block_ts } }
  }
}
```

## Related references

- [`contracts.md`](contracts.md): live Perp, Oracle, and vault queries.
- [`rest.md`](rest.md): public aggregates rather than entity history.
- Private agent skill `sai-db`: table ownership, aggregation, and freshness.
