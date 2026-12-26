# Pumpkin CoreProtect

A port of [CoreProtect](https://github.com/PlayPro/CoreProtect) for Pumpkin: it logs what happens to blocks and containers, shows who did it, and rolls it back. Commands, messages, options and defaults are CoreProtect's, and its [documentation](https://docs.coreprotect.net/commands/) applies, except for what is listed below.

This is not the original CoreProtect and isn't supported by its authors.

## Undo griefing

1. `/co inspect` turns the inspector on. Left-click a block to see its history, right-click a chest to see who took what, or right-click a block to see what was next to it. `/co inspect` again turns it off.
2. `/co rollback u:Steve t:2h r:20` undoes what Steve did in the last 2 hours within 20 blocks. Without `r:` it is 10 blocks, and `r:#global` is everywhere.
3. `/co undo` takes the last rollback back.

Add `#preview` to see a rollback first, then `/co apply` or `/co cancel`. Damage without a player has names such as `u:#creeper`, `u:#tnt`, `u:#fire` and `u:#enderman`. `/co lookup` takes the same parameters and changes nothing. `/co help` lists the rest.

Only what happened while the plugin was running can be rolled back.

Operators (level 2+) may use all of it. Others need permissions, which are CoreProtect's with `pumpkin-coreprotect:` in place of `coreprotect.`, such as `pumpkin-coreprotect:inspect`.

## Files

In `plugins/data/pumpkin-coreprotect`:

- `config.yml`: the options, read again by `/co reload`
- `blacklist.txt`: users, blocks and commands that aren't logged, one on each line
- `database.redb`: the log. A million rows take about 150 MB. `/co purge t:30d` deletes what is older than 30 days.

The plugin needs the permissions `fs.read.data` and `fs.write.data`, and works with `max_memory_mb = 64`.

## Differences from CoreProtect

- The database is redb, not SQLite or MySQL. Databases of CoreProtect can't be read.
- Dropped and picked up items (`a:item`, `a:inventory`), `#summary`, WorldEdit selections, per-world options, translations and the API for other plugins don't exist.
- Mobs that are brought back are new ones, without their name, color or owner.

Pumpkin doesn't report these to plugins, so they are not logged:

- item frames, paintings and armor stands
- who lit TNT: it is always `#tnt`
- hopper minecarts: what they take counts for nobody

## Build

`cargo build --release --target wasm32-wasip3`

## License

Artistic License 2.0, as CoreProtect. See `LICENSE`. This is a modified version: it was rewritten in Rust for Pumpkin, under another name, with the differences above.
