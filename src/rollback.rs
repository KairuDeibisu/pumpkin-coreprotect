//! `/co rollback` and `/co restore`, with previews and undoing them.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    time::{Duration, Instant},
};

use pumpkin_plugin_api::{
    Player, Server, World,
    common::Position,
    host::world::BlockFlags,
    scheduler::schedule_delayed_task,
    uuid::Uuid,
};

use crate::{
    entities,
    lookup::{catch_up, filter, hunt},
    nbt::{Item, Tag},
    params::{Params, Radius},
    record::strip,
    state,
    store::{Action, Found},
    text::{User, amount, text},
    world::{self, Block, Pos, add, is_loaded, to_host},
};

/// How long to work in one tick. The rest waits for the next one.
const WORK_TIME: Duration = Duration::from_millis(15);

/// World and chunk.
type Chunk = (u32, (i32, i32));

/// What a rollback changed, to undo it.
#[derive(Clone)]
pub struct Last {
    rows: Vec<Found>,
    restore: bool,
    lines: Vec<String>,
    containers: bool,
}

/// Blocks that only one player sees.
pub struct Preview {
    params: Params,
    restore: bool,
    world: String,
    blocks: Vec<Pos>,
}

#[derive(Default)]
struct Count {
    items: u64,
    entities: u64,
    blocks: u64,
    chunks: u64,
}

struct Work {
    user: User,
    restore: bool,
    preview: bool,
    silent: bool,
    /// Whether containers were asked for, and nothing else.
    containers: bool,
    /// The lines about the parameters.
    lines: Vec<String>,
    /// All rows, newest first.
    rows: Vec<Found>,
    /// Rows by world and chunk, in the order in which they are changed.
    chunks: VecDeque<(Chunk, Vec<u64>)>,
    count: Count,
    started: Instant,
    seen: Vec<Pos>,
    seen_in: String,
}

pub fn word(restore: bool) -> &'static str {
    if restore { "restore" } else { "rollback" }
}
fn title(restore: bool) -> &'static str {
    if restore { "Restore" } else { "Rollback" }
}

/// `/co rollback` and `/co restore`.
pub async fn run(user: User, server: Server, params: Params, restore: bool) {
    if let Err(problems) = start(&user, &server, &params, restore) {
        for problem in problems {
            user.tell(&problem);
        }
        return;
    }
    let (default, preview) = (state().config.default_radius, params.flags.preview);
    let mut radius = params.radius;
    let placed = user.player.is_some() || params.center.is_some();
    if radius.is_none() && !params.global && params.world.is_none() && placed && default > 0 {
        radius = Some(Radius { x: default, y: None, z: default });
    }
    let mut filter = match filter(&user, &server, &params, radius) {
        Ok(filter) => filter,
        Err(problem) => return user.tell(&problem),
    };
    {
        let mut state = state();
        // It would explode again. Unless it is asked for.
        let tnt = state.store.word("minecraft:tnt");
        if !filter.kinds.contains(&tnt) {
            filter.not_kinds.insert(tnt);
        }
        if filter.actions.is_empty() {
            filter.actions = vec![Action::Break, Action::Place, Action::Sign];
            if state.config.rollback_entities {
                filter.actions.push(Action::Kill);
            }
            if state.config.rollback_items && !preview {
                filter.actions.extend([Action::Remove, Action::Add]);
            }
        }
        state.rolling = true;
    }
    let lines = describe(&params, radius);
    let users = users(&params);
    let what = if preview { "Preview" } else { title(restore) };
    user.tell(&format!("{what} started on \"{users}\"."));
    catch_up(&server).await;
    let search = state().store.search(filter);
    let silent = params.flags.silent;
    let containers = params.actions.iter().any(|a| matches!(a, Action::Remove | Action::Add));
    let rows = Last { rows: Vec::new(), restore, lines, containers };
    if preview {
        let world = user.player.as_ref().map(|p| p.get_world().get_dimension()).unwrap_or_default();
        let preview = Preview { params, restore, world, blocks: Vec::new() };
        state().previews.insert(user.key.clone(), preview);
    }
    hunt(server, search, move |server, found| async move {
        work(server, user, Last { rows: found, ..rows }, preview, silent).await;
    });
}

/// What is wrong with a rollback.
fn start(user: &User, server: &Server, params: &Params, restore: bool) -> Result<(), Vec<String>> {
    _ = server;
    let word = word(restore);
    let one = |problem: String| Err(vec![problem]);
    let state = state();
    if state.rolling {
        return one("A rollback/restore is already in progress.".into());
    }
    if state.purging {
        return one("Purge in progress. Please try again later.".into());
    }
    if params.flags.count || params.flags.summary {
        let flag = if params.flags.count { "#count" } else { "#summary" };
        return one(format!("\"{flag}\" is not a supported parameter."));
    }
    if params.flags.preview && user.player.is_none() {
        return one("You can only preview rollbacks in-game.".into());
    }
    if params.users.is_empty() && params.radius.is_none() {
        return one(format!("You did not specify a {word} user."));
    }
    // From the console there is no place for the default radius.
    let anywhere = params.global || params.world.is_some() || params.radius.is_some();
    if user.player.is_none() && params.center.is_none() && !anywhere {
        return one(format!("You did not specify a {word} radius."));
    }
    if !params.actions.iter().all(|action| action.reversible()) || !params.filter.is_empty() {
        return one("That action is not supported by the command.".into());
    }
    let container = |action: &Action| matches!(action, Action::Remove | Action::Add);
    if params.flags.preview && params.actions.iter().any(container) {
        return one("You can't preview container transactions.".into());
    }
    let max = state.config.max_radius;
    if max > 0 && params.radius.is_some_and(|radius| radius.largest() > max) {
        return Err(vec![
            format!("The maximum {word} radius is {max}."),
            format!("Use \"r:#global\" to do a global {word}"),
        ]);
    }
    if params.time.start == 0 {
        return one(format!("Please specify the amount of time to {word}."));
    }
    Ok(())
}

fn users(params: &Params) -> String {
    match &params.world {
        _ if !params.users.is_empty() => params.users.join(", "),
        Some(world) => format!("#{world}"),
        None => "#global".to_owned(),
    }
}

/// The lines that say what was asked for.
fn describe(params: &Params, radius: Option<Radius>) -> Vec<String> {
    let mut lines = vec![users(params), format!("Time range: {}.", params.time.text)];
    if let Some(radius) = radius {
        lines.push(format!("Radius: {}.", amount(radius.largest() as u64, "block", "blocks")));
    } else if let Some(world) = &params.world {
        lines.push(format!("Restricted to world \"{world}\"."));
    }
    let has = |action| params.actions.contains(&action);
    let mut action = |name: &str| lines.push(format!("Restricted to action \"{name}\"."));
    match (has(Action::Remove), has(Action::Add)) {
        (true, true) => action("container"),
        (true, false) => action("-container"),
        (false, true) => action("+container"),
        _ => {}
    }
    match (has(Action::Break), has(Action::Place)) {
        (true, true) => action("block"),
        (true, false) => action("-block"),
        (false, true) => action("+block"),
        _ => {}
    }
    if has(Action::Sign) {
        action("sign");
    }
    if has(Action::Kill) {
        action("kill");
    }
    // Named after what they all are.
    let types = |list: &[String]| {
        let id = |name: &String| if name.contains(':') { name.clone() } else { format!("minecraft:{name}") };
        let block = |name: &String| Block { name: id(name), state: String::new() }.id().is_some();
        let entity = |name: &String| entities::from_id(id(name).trim_start_matches("minecraft:")).is_some();
        let kind = if list.iter().all(block) {
            "block"
        } else if list.iter().all(entity) {
            "entity"
        } else {
            "target"
        };
        format!("{kind} {}", if list.len() == 1 { "type" } else { "types" })
    };
    if !params.include.is_empty() {
        lines.push(format!("Included {}: \"{}\".", types(&params.include), params.include.join(", ")));
    }
    let (users, kinds): (Vec<String>, Vec<String>) = {
        let state = state();
        let user = |name: &String| name.starts_with('#') || state.store.find_user(name).is_some();
        params.exclude.iter().cloned().partition(user)
    };
    if !kinds.is_empty() {
        lines.push(format!("Excluded {}: \"{}\".", types(&kinds), kinds.join(", ")));
    }
    if !users.is_empty() {
        let word = if users.len() == 1 { "user" } else { "users" };
        lines.push(format!("Excluded {word}: \"{}\".", users.join(", ")));
    }
    lines
}

async fn work(server: Server, user: User, what: Last, preview: bool, silent: bool) {
    let Last { rows, restore, lines, containers } = what;
    let here = user.player.as_ref().map(|p| p.get_position());
    let mut by_chunk: HashMap<Chunk, Vec<u64>> = HashMap::new();
    for row in &rows {
        by_chunk.entry((row.world, row.chunk)).or_default().push(row.id);
    }
    let mut chunks: Vec<_> = by_chunk.into_iter().collect();
    // The nearest first.
    let distance = |(x, z): (i32, i32)| {
        let (px, _, pz) = here.unwrap_or_default();
        (f64::from(x) * 16.0 + 8.0 - px).powi(2) + (f64::from(z) * 16.0 + 8.0 - pz).powi(2)
    };
    chunks.sort_by(|a, b| distance(a.0.1).total_cmp(&distance(b.0.1)).then(a.0.cmp(&b.0)));
    if restore {
        for (_, ids) in &mut chunks {
            ids.reverse();
        }
    }
    let work = Work {
        user,
        restore,
        preview,
        silent,
        containers,
        lines,
        rows,
        chunks: chunks.into(),
        count: Count::default(),
        started: Instant::now(),
        seen: Vec::new(),
        seen_in: String::new(),
    };
    step(server, work).await;
}

async fn step(server: Server, mut work: Work) {
    let began = Instant::now();
    while let Some(((world, chunk), ids)) = work.chunks.pop_front() {
        let name = state().store.text(world).to_owned();
        if let Some(world) = world::worlds(&server).get(&name) {
            change(&server, &mut work, world, &name, chunk, &ids).await;
        }
        if began.elapsed() > WORK_TIME && !work.chunks.is_empty() {
            schedule_delayed_task(1, move |server| step_later(server, work));
            return;
        }
    }
    finish(work);
}

fn step_later(server: Server, work: Work) -> std::pin::Pin<Box<dyn Future<Output = ()>>> {
    Box::pin(step(server, work))
}

/// What a block should become.
enum Target {
    Air,
    Block(Block, Vec<u8>),
}

/// Changes one chunk.
async fn change(
    server: &Server,
    work: &mut Work,
    world: &World,
    name: &str,
    (cx, cz): (i32, i32),
    ids: &[u64],
) {
    if !world.is_chunk_loaded(cx, cz)
        && (work.preview || world.load_chunk(cx, cz, false).await.is_none())
    {
        return;
    }
    let restore = work.restore;
    // The last one counts: for a rollback the oldest, for a restore the newest.
    let mut blocks: BTreeMap<(i32, i32, i32), Target> = BTreeMap::new();
    let mut signs: HashMap<Pos, Tag> = HashMap::new();
    let mut items: BTreeMap<(Pos, Item), (i64, Vec<u64>)> = BTreeMap::new();
    let mut mobs = Vec::new();
    let mut applied = Vec::new();
    {
        let state = state();
        let rows = state.store.rows(ids).unwrap_or_default();
        for (id, row) in rows {
            let pos = [row.x, row.y, row.z];
            let kind = state.store.text(row.kind).to_owned();
            match row.action {
                Action::Break | Action::Place => {
                    let exists = (row.action == Action::Break) != restore;
                    let target = if exists {
                        let properties = state.store.text(row.state).to_owned();
                        Target::Block(Block { name: kind, state: properties }, row.meta)
                    } else {
                        Target::Air
                    };
                    // From the bottom up.
                    blocks.insert((row.y, row.x, row.z), target);
                    signs.remove(&pos);
                    applied.push(id);
                }
                Action::Sign => {
                    let text = Tag::read(&row.meta);
                    let side = if restore { "after" } else { "before" };
                    if let Some(tag) = text.as_ref().and_then(|tag| tag.get(side)) {
                        signs.insert(pos, tag.clone());
                    }
                    applied.push(id);
                }
                // Only what isn't undone yet, or is for a restore.
                Action::Remove | Action::Add if row.rolled_back == restore => {
                    let back = (row.action == Action::Remove) != restore;
                    let amount = i64::from(row.amount) * if back { 1 } else { -1 };
                    let entry = items.entry((pos, Item { id: kind, nbt: row.meta })).or_default();
                    entry.0 += amount;
                    entry.1.push(id);
                }
                Action::Kill if row.rolled_back == restore && kind != "minecraft:player" => {
                    mobs.push((id, pos, kind));
                }
                _ => {}
            }
        }
    }

    let changed_before = work.count.blocks;
    let flags = BlockFlags::NOTIFY_LISTENERS
        | BlockFlags::FORCE_STATE
        | BlockFlags::SKIP_DROPS
        | BlockFlags::SKIP_BLOCK_ADDED_CALLBACK
        | BlockFlags::SKIP_REDSTONE_WIRE_STATE_REPLACEMENT;
    let mut changed = Vec::new();
    for ((y, x, z), target) in blocks {
        let (pos, nbt) = ([x, y, z], if let Target::Block(_, nbt) = &target { nbt } else { &Vec::new() });
        let old = world.get_block_state_id(to_host(pos));
        let new = match &target {
            Target::Air => air_at(old),
            Target::Block(block, _) => match block.id() {
                Some(id) => id,
                None => continue,
            },
        };
        if old == new {
            // Its text or pattern may still differ. Containers keep what is in them.
            let block = Block::of(old);
            if !work.preview && !nbt.is_empty() && !block.is_container() {
                let now = world.get_block_entity_nbt(to_host(pos)).map(|now| strip(&block, &now));
                if now.as_ref() != Some(nbt) {
                    _ = world.set_block_entity_nbt(to_host(pos), nbt);
                }
            }
            continue;
        }
        work.count.blocks += 1;
        if work.preview {
            if let Some(player) = &work.user.player {
                player.send_block_change(to_host(pos), new);
            }
            name.clone_into(&mut work.seen_in);
            work.seen.push(pos);
            continue;
        }
        world.set_block_state(to_host(pos), new, flags).await;
        if !nbt.is_empty() {
            _ = world.set_block_entity_nbt(to_host(pos), nbt);
        }
        changed.push(pos);
    }
    if work.count.blocks > changed_before {
        work.count.chunks += 1;
    }
    if work.preview {
        return;
    }

    for (pos, nbt) in signs {
        let block = Block::at(world, pos);
        if block.name.ends_with("sign") {
            let nbt = nbt.write();
            let now = world.get_block_entity_nbt(to_host(pos)).map(|now| strip(&block, &now));
            if now.as_ref() != Some(&nbt) && world.set_block_entity_nbt(to_host(pos), &nbt).is_ok() {
                // Clients only hear about the text with the block.
                let id = world.get_block_state_id(to_host(pos));
                world.set_block_state(to_host(pos), id, flags).await;
                work.count.blocks += 1;
            }
        }
    }
    // Removes first, so that there is room.
    let mut items: Vec<_> = items.into_iter().collect();
    items.sort_by_key(|(_, (amount, _))| *amount);
    for ((pos, item), (amount, ids)) in items {
        if exchange(world, pos, &item, amount).await {
            work.count.items += amount.unsigned_abs();
            applied.extend(ids);
        }
    }
    for (id, [x, y, z], kind) in mobs {
        let plain = kind.strip_prefix("minecraft:").unwrap_or(&kind);
        if restore {
            let spawned = state().spawned.remove(&id);
            let Some((high, low)) = spawned else { continue };
            let Some(entity) = world.get_entity_by_uuid(Uuid { high, low }) else { continue };
            entity.remove();
        } else {
            let Some(kind) = entities::from_id(plain) else { continue };
            let position: Position = (f64::from(x) + 0.5, f64::from(y), f64::from(z) + 0.5);
            let id_of = world.spawn_entity(kind, position).await.get_uuid();
            state().spawned.insert(id, (id_of.high, id_of.low));
        }
        work.count.entities += 1;
        applied.push(id);
    }
    save_players(server, name, world, &changed).await;
    if let Err(e) = state().store.mark(&applied, !restore) {
        tracing::error!("The log could not be changed: {e}");
    }
}

/// Air, or water where a block was in water.
fn air_at(old: u16) -> u16 {
    let old = Block::of(old);
    let name = if old.property("waterlogged") == "true" { "minecraft:water" } else { "minecraft:air" };
    Block { name: name.to_owned(), state: String::new() }.id().unwrap_or_default()
}

/// Puts items back into a container, or takes them out if `amount` is negative. False if there is
/// no container.
async fn exchange(world: &World, pos: Pos, item: &Item, amount: i64) -> bool {
    let halves = world::container(world, pos);
    if halves.is_empty() {
        return false;
    }
    let place = state().store.word(&world.get_dimension());
    if let Some(watch) = state().watches.open.get_mut(&(place, halves[0])) {
        watch.reset = true;
    }
    let Some(one) = item.stack(1) else { return false };
    let size = u64::from(one.get_max_count().await.max(1));
    let mut left = amount.unsigned_abs();
    for half in halves {
        let Some(inventory) = world::inventory(world, half) else { continue };
        while left > 0 {
            let part = left.min(size);
            let Some(stack) = item.stack(part as u32) else { return false };
            let rest = if amount > 0 {
                inventory.add_item(stack).await
            } else {
                inventory.remove_item_stack(stack).await
            };
            let rest = match rest {
                Some(rest) => u64::from(rest.get_count().await).min(part),
                None => 0,
            };
            left -= part - rest;
            if rest > 0 {
                break;
            }
        }
    }
    true
}

/// Nobody should be stuck in a block that came back.
async fn save_players(server: &Server, name: &str, world: &World, changed: &[Pos]) {
    for player in server.get_all_players() {
        let own = player.get_world();
        if own.get_dimension() != name {
            continue;
        }
        let (x, y, z) = player.get_position();
        let feet = [x.floor() as i32, y.floor() as i32, z.floor() as i32];
        let solid = |pos: Pos| is_loaded(world, pos) && world.get_block_state(to_host(pos)).is_solid;
        let body = [feet, add(feet, [0, 1, 0])];
        if !body.iter().any(|pos| changed.contains(pos) && solid(*pos)) {
            continue;
        }
        let mut up = feet;
        while up[1] < world.get_max_y() && (solid(up) || solid(add(up, [0, 1, 0]))) {
            up[1] += 1;
        }
        player.teleport((x, f64::from(up[1]), z), None, None, own).await;
        player.send_system_message(
            pumpkin_plugin_api::text::TextComponent::from_legacy_string(
                "§3CoreProtect §f- Teleported you to safety.",
            ),
            false,
        );
    }
}

fn finish(work: Work) {
    let Work { user, restore, preview, silent, containers, mut lines, rows, count, started, seen, seen_in, .. } = work;
    let mut state = state();
    state.rolling = false;
    let verbose = state.config.verbose;
    let asked = lines.clone();
    let what = if preview { "Preview" } else { title(restore) };
    lines[0] = format!("{what} completed for \"{}\".", lines[0]);
    let mut parts = Vec::new();
    if count.items > 0 || containers {
        parts.push(amount(count.items, "item", "items"));
    }
    if count.entities > 0 {
        parts.push(amount(count.entities, "entity", "entities"));
    }
    if count.blocks > 0 || !containers || preview {
        parts.push(amount(count.blocks, "block", "blocks"));
    }
    if verbose && !preview && parts.len() < 3 {
        parts.push(amount(count.chunks, "chunk", "chunks"));
    }
    let modified = if preview { "Modifying" } else { "Modified" };
    lines.push(format!("{modified} {}.", parts.join(", ")));
    if !preview {
        let seconds = (started.elapsed().as_secs_f64() * 10.0).round() / 10.0;
        lines.push(format!("Time taken: {seconds} {}.", if seconds == 1.0 { "second" } else { "seconds" }));
        state.rollbacks.insert(user.key.clone(), Last { rows, restore, lines: asked, containers });
    } else if let Some(preview) = state.previews.get_mut(&user.key) {
        (preview.blocks, preview.world) = (seen, seen_in);
    }
    if silent && !preview {
        return;
    }
    user.send(text("§f-----"));
    for line in &lines {
        user.tell(line);
    }
    user.send(text("§f-----"));
    if preview {
        user.tell("Please select: \"/co apply\" or \"/co cancel\".");
    }
}

/// `/co undo`: does the opposite with the same rows.
pub async fn undo(user: User, server: Server) {
    if state().previews.contains_key(&user.key) {
        return cancel(&user);
    }
    let last = {
        let mut state = state();
        if state.rolling {
            drop(state);
            return user.tell("A rollback/restore is already in progress.");
        }
        let last = state.rollbacks.remove(&user.key);
        state.rolling = last.is_some();
        last
    };
    let Some(last) = last else {
        return user.tell("No previous rollback/restore found.");
    };
    let last = Last { restore: !last.restore, ..last };
    user.tell(&format!("{} started on \"{}\".", title(last.restore), last.lines[0]));
    catch_up(&server).await;
    work(server, user, last, false, false).await;
}

/// `/co apply` does what the preview showed.
pub async fn apply(user: User, server: Server) {
    let preview = state().previews.remove(&user.key);
    let Some(Preview { mut params, restore, .. }) = preview else {
        return user.tell("No pending rollback/restore found.");
    };
    params.flags.preview = false;
    run(user, server, params, restore).await;
}

/// `/co cancel` shows the real blocks again.
pub fn cancel(user: &User) {
    let preview = state().previews.remove(&user.key);
    let Some(preview) = preview else {
        return user.tell("No pending rollback/restore found.");
    };
    if let Some(player) = &user.player {
        show_real(player, &preview);
    }
    user.tell("Preview cancelled.");
}

fn show_real(player: &Player, preview: &Preview) {
    let world = player.get_world();
    if world.get_dimension() == preview.world {
        for pos in &preview.blocks {
            if is_loaded(&world, *pos) {
                player.send_block_change(to_host(*pos), world.get_block_state_id(to_host(*pos)));
            }
        }
    }
}
