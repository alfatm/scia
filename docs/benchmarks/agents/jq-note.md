In a shell the same `scia` prints JSON, so one command with `jq` can ask several questions and compute the answer from them:

- `scia calls Type/method --all`: `.result.items[]` with `.file`, `.path` (the caller), `.line`, `.kind`, `.calls`
- `scia refs 'Type/a|Type/b|c' --count`: at most 20 symbols a call; `.result.symbols[]` with `.symbol`, `.refs.total`, `.refs.files[]` (`.file`, `.count`)
- `scia refs Type/method --group-by symbol --all`: `.result.items[]` with `.file`, `.line`, `.symbol` (the function around the use)
- `scia implementations Trait`: `.result.items[]` with `.path` (`impl Trait for Type`), `.file`, `.line`
- `scia outline FILE --all`: `.result.items[]` with `.path`, `.kind`, `.startLine`
- each may take `--file FILE_OF_THE_DEFINITION`; places that the server does not know are in `.meta.warnings[].message`

For example, how often each method of a type is used:

```sh
names=$(scia outline src/pool.rs --all | jq -r '[.result.items[].path | select(startswith("impl Pool/")) | sub("impl "; "")] | join("|")')
scia refs "$names" --count | jq -r '.result.symbols[] | "\(.symbol) \(.refs.total)"'
```

Or the callers of `Pool/take` that do not call `Pool/give`:

```sh
callers() { scia calls "$1" --all | jq -r '.result.items[] | "\(.file) \(.path)"' | sort -u; }
comm -23 <(callers Pool/take) <(callers Pool/give)
```
