# Cloning — `~` layout (NibiruChain and related)

Use this when recreating the machine layout under **`~`**. All **NibiruChain** URLs use SSH; ensure `git@github.com` works for your keys.

## Discover NibiruChain slugs

```bash
gh repo list NibiruChain --limit 500 --json name --jq '.[].name' | sort
```

If the list truncates, raise `--limit` or run `gh api orgs/NibiruChain/repos --paginate`.

## NibiruChain — `git clone` (slug → local folder)

From an empty or partial `~`, run only the lines you still need (skip if the directory already exists).

```bash
cd "$HOME"

git clone git@github.com:NibiruChain/nibiru.git nibiru
git clone git@github.com:NibiruChain/go-ethereum.git nibi-geth
git clone git@github.com:NibiruChain/go-heartmonitor.git nibi-go-hm
git clone git@github.com:NibiruChain/ts-sdk.git nibi-ts-sdk
git clone git@github.com:NibiruChain/nibi-web.git nibi-web
git clone git@github.com:NibiruChain/sai-web.git sai-web
git clone git@github.com:NibiruChain/sai-perps.git sai-perps
git clone git@github.com:NibiruChain/sai-keeper.git sai-keeper
git clone git@github.com:NibiruChain/sai-docs.git sai-docs
git clone git@github.com:NibiruChain/iac.git nibi-iac
```

The **`nibiru`** checkout also contains **`nibiru/lib/sai-trading/`** (trading bot automation); there is **no** separate clone for that path.

Sanity-check: `git -C ~/<folder> remote get-url origin` should show `NibiruChain/<slug>.git`; the **`folder`** name is chosen for ergonomics and may not equal **`slug`** (see table in [SKILL.md](./SKILL.md)).

## Wasm / toolchain (upstream CosmWasm, not NibiruChain)

```bash
cd "$HOME"

git clone git@github.com:CosmWasm/cosmwasm.git wasm-cosmwasm
```

Nibiru's maintained WasmVM, Rust VM, Wasmer runtime, and contracts are already
inside the `nibiru` checkout. Do not recreate the retired `wasm-go-wasmvm`
or `nibi-wasm` checkouts for maintained Nibiru work. The standalone Nibiru forks
are public archives; use them only when historical source or releases are needed.

## Upstream Developer Tools

```bash
git clone git@github.com:openai/codex.git "$HOME/codex"
git clone git@github.com:Unique-Divine/grok-build.git "$HOME/grok-build"
git clone git@github.com:mbrt/gmailctl.git "$HOME/gmailctl"
git clone git@github.com:gitroomhq/postiz-app.git "$HOME/postiz-app"
git clone git@github.com:gitroomhq/postiz-agent.git "$HOME/postiz-agent"
git clone git@github.com:xdevplatform/xurl.git "$HOME/xurl"
git clone git@github.com:openclaw/wacli.git "$HOME/wacli"
git clone git@github.com:Unique-Divine/omarchy.git "$HOME/omarchy"
git clone git@github.com:storytold/photocraft.git "$HOME/photocraft"
```

## Personal repos (examples)

These are **outside** `NibiruChain`; URLs follow your forks.

```bash
cd "$HOME"

git clone git@github.com:Unique-Divine/boku.git boku

git clone git@github.com:Unique-Divine/open-sai.git open-sai

# ud-web: replace with your fork if different
git clone git@github.com:Unique-Divine/ud-web.git ud-web
```

## Optional: idempotent **`clone`** function

Runs the same clones as above; skips directories that already contain **`.git`**. Paste into **`~/.zshrc`** or run in a subshell:

```bash
clone_nibiruchain_ki() {
  (
    cd "$HOME" || return 1
    clone_into() {
      local slug="$1" dir="$2"
      if [[ -d "$dir/.git" ]]; then
        echo "skip existing: $dir"
        return 0
      fi
      git clone "git@github.com:NibiruChain/${slug}.git" "$dir"
    }
    clone_into nibiru               nibiru
    clone_into go-ethereum           nibi-geth
    clone_into go-heartmonitor       nibi-go-hm
    clone_into ts-sdk                nibi-ts-sdk
    clone_into nibi-web              nibi-web
    clone_into sai-web               sai-web
    clone_into sai-perps             sai-perps
    clone_into sai-keeper            sai-keeper
    clone_into sai-docs              sai-docs
    clone_into iac                   nibi-iac
  )
}
```

Then **`clone_nibiruchain_ki`**.

## Remote check (one-liner)

```bash
for d in nibiru nibi-geth nibi-go-hm nibi-ts-sdk nibi-web sai-web sai-perps sai-keeper sai-docs nibi-iac; do
  printf '%s: ' "$d"
  git -C "$HOME/$d" remote get-url origin 2>/dev/null || echo "(missing)"
done
```
