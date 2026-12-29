# Look Something Up on Sai Explore

Sai Explore at `https://sai.fun/explore` shows accounts, transactions,
blocks, and Teller transfers on Sai L1 mainnet. Use this page to build a
link for a user, or to say what a pasted value opens.

## Look Up Any Value

Put the value in query parameter `q`. Sai Explore works out what it is and
opens the right page.

```text
https://sai.fun/explore?q=VALUE
```

URL-encode `VALUE` when it is itself a URL.

## What You Can Look Up

- **An account.** An EVM address (`0x` and 40 hex characters) or a Nibiru
  address (`nibi1…`). Both forms of one account open the same page, which
  shows its trades, positions, vault deposits, and fees.
- **A contract.** An EVM contract address or a Wasm contract address
  (`nibi1…`, the longer form). Contracts Sai has reviewed, such as Wrapped
  Nibiru (WNIBI), have their own page with verified source.
- **A transaction.** An EVM hash (`0x` and 64 hex characters) or a Cosmos
  hash (64 hex characters without `0x`). The page shows what the
  transaction did, such as the trade it opened, and its block.
- **A Teller transfer.** A transfer ID or CCTP message hash, which look
  like a transaction hash, or a CCTP nonce, which is a plain number. A
  number opens the Teller page with that transfer.
- **A link that contains one of these.** Paste the whole URL as the value.
  Sai Explore reads the address or hash out of it and never requests the
  URL.

Letter case does not matter for addresses or hashes.

## Link Straight to a Page

Use a direct path when you already know what the value is.

```text
https://sai.fun/explore/account/ADDRESS
https://sai.fun/explore/tx/HASH
https://sai.fun/explore/block/HEIGHT
```

A block opens only through its direct path. In `q`, a plain number is a
Teller transfer, not a block height.

## Examples

```text
https://sai.fun/explore?q=0x0cacf669f8446beca826913a3c6b96acd4b02a97
https://sai.fun/explore?q=nibi1d2fg5gdlqympuhrqflh2gf3q55263dncmmcm2u
https://sai.fun/explore/block/50448741
```

The first opens the Wrapped Nibiru (WNIBI) contract page, the second an
account by its Nibiru address, and the third a block.

## Limits

- **Mainnet only.** No parameter selects testnet. Sai Explore ignores
  `?mode=test`, which belongs to the Nibiru app.
- **No short form.** `https://sai.fun/explore/VALUE` is not a page. Use
  `q` or a direct path.
- **A value Sai Explore cannot place** leaves the user on the Explore home
  page.
- **A page loading does not mean the record exists.** A hash that is not
  on mainnet shows "Waiting for this transaction", and an address with no
  Sai activity shows "No Sai activity yet". Read the page, or query the
  data with [GraphQL](../references/graphql.md), before telling a user that
  a transaction or account exists.

## Related Pages

- [references/graphql.md](../references/graphql.md): the indexed trades and
  transfers behind these pages.
- [references/contracts.md](../references/contracts.md): live contract
  state for an address.
