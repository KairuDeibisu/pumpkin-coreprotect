//! Records what changes in the world. CoreProtect's listeners.
//!
//! The server tells about nearly everything before it happens, and not always what comes of it. So
//! what is there is noted, and compared with what is there a moment later.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use pumpkin_plugin_api::{
    Context, Entity, EntityType, ItemStack, Player, Server, World,
    events::*,
    host::event::InteractAction,
    scheduler::schedule_delayed_task,
    uuid,
};

use crate::{
    State, entities,
    nbt::Tag,
    state,
    store::{Action, Row, now},
    watch,
    world::{self, Block, Pos, SIDES, add, direction, from_host, is_loaded, to_host},
};

/// World and position.
pub type Place = (u32, Pos);

/// By then a change that was announced has happened.
const DELAY: Duration = Duration::from_millis(45);
/// Pistons take two ticks, and may wait for others.
const PISTON_DELAY: Duration = Duration::from_millis(400);
/// How long blocks that break off belong to who broke the block that held them.
const CAUSE_TIME: Duration = Duration::from_secs(3);
/// Forget old things when there are this many.
const MANY: usize = 4096;

/// What is there before something changes.
pub struct Note {
    before: Arc<Block>,
    nbt: Option<Vec<u8>>,
    stacks: Vec<ItemStack>,
    user: u32,
    /// Whether this very block is changed. Others only count if they become another block.
    main: bool,
    at: Instant,
    delay: Duration,
}

/// What may change in the world without an event, as far as it is remembered.
#[derive(Default)]
pub struct Traces {
    notes: HashMap<Place, Note>,
    waiting: bool,
    /// Who broke a block that others may have been attached to.
    causes: HashMap<Place, (u32, Instant)>,
    clicks: HashMap<Place, (u32, Instant)>,
    /// Whose water or lava it is.
    flows: HashMap<Place, u32>,
    /// Where water and lava without a player already flowed.
    spread: HashMap<Place, &'static str>,
    /// Who made a block fall, by the id of its entity.
    falling: HashMap<i32, (u32, Instant)>,
    hits: HashMap<i32, (u32, Instant)>,
    /// What pistons last did.
    pistons: HashMap<Place, (String, Instant)>,
    hoppers: HashMap<(Place, bool, String), u32>,
}

fn forget<K: std::hash::Hash + Eq>(map: &mut HashMap<K, (u32, Instant)>, age: Duration) {
    if map.len() > MANY {
        map.retain(|_, (_, at)| at.elapsed() < age);
    }
}

fn block_of((x, y, z): (f64, f64, f64)) -> Pos {
    [x.floor() as i32, y.floor() as i32, z.floor() as i32]
}

impl State {
    /// The same states come up all the time.
    pub fn block(&mut self, id: u16) -> Arc<Block> {
        self.blocks.entry(id).or_insert_with(|| Arc::new(Block::of(id))).clone()
    }
    fn block_at(&mut self, world: &World, pos: Pos) -> Arc<Block> {
        self.block(world.get_block_state_id(to_host(pos)))
    }

    pub fn player(&mut self, player: &Player) -> u32 {
        self.store.player(&player.get_name(), &uuid::to_string(player.get_id())).0
    }

    #[expect(clippy::too_many_arguments, reason = "these are the columns of the log")]
    pub fn log(
        &mut self,
        user: u32,
        action: Action,
        (world, [x, y, z]): Place,
        kind: &str,
        block_state: &str,
        amount: u32,
        meta: Vec<u8>,
    ) {
        if self.blacklist.has(self.store.user_name(user), kind) {
            return;
        }
        let (kind, block_state) = (self.store.word(kind), self.store.word(block_state));
        let row = Row {
            time: now(),
            user,
            action,
            world,
            x,
            y,
            z,
            kind,
            state: block_state,
            amount,
            meta,
            rolled_back: false,
        };
        self.store.add(row);
    }

    fn note(&mut self, world: &World, place: Place, user: u32, main: bool, delay: Duration) {
        if !is_loaded(world, place.1) {
            return;
        }
        let before = self.block_at(world, place.1);
        if !main && (before.is_liquid() || before.is_fire()) {
            return;
        }
        if let Some(earlier) = self.traces.notes.get_mut(&place) {
            // Nothing happened yet, so this is about the same change. The one who changes this
            // very block matters more than who changes one next to it.
            if earlier.before == before {
                if main || !earlier.main {
                    earlier.user = user;
                }
                earlier.main |= main;
                earlier.at = Instant::now();
                return;
            }
        }
        let nbt = before.has_entity().then(|| world.get_block_entity_nbt(to_host(place.1))).flatten();
        let stacks = if before.is_container() && !before.name.ends_with("shulker_box") {
            world::contents(world, &[place.1]).unwrap_or_default()
        } else {
            Vec::new()
        };
        let note = Note { before: before.clone(), nbt, stacks, user, main, at: Instant::now(), delay };
        if let Some(earlier) = self.traces.notes.insert(place, note) {
            // Two changes shortly after each other. What came of the first is here now.
            self.done.push((place, earlier, before));
        }
        if !std::mem::replace(&mut self.traces.waiting, true) {
            wait();
        }
    }

    fn changes(&mut self, world: &World, place: Place, user: u32) {
        self.note(world, place, user, true, DELAY);
    }

    /// A block that may break, with everything that is attached to it.
    fn breaks(&mut self, world: &World, place: Place, user: u32) {
        self.changes(world, place, user);
        self.loosens(world, place, user);
    }

    fn loosens(&mut self, world: &World, (w, pos): Place, user: u32) {
        forget(&mut self.traces.causes, CAUSE_TIME);
        self.traces.causes.insert((w, pos), (user, Instant::now()));
        if self.config.natural_break {
            for side in SIDES {
                let next = (w, add(pos, side));
                if !self.block_at(world, next.1).is_air() {
                    self.note(world, next, user, false, DELAY);
                }
            }
        }
    }

    /// Who broke this block, or one next to it, just now.
    fn cause(&self, (w, pos): Place) -> Option<u32> {
        let near = std::iter::once(pos).chain(SIDES.map(|side| add(pos, side)));
        near.filter_map(|pos| self.traces.causes.get(&(w, pos)))
            .filter(|(_, at)| at.elapsed() < CAUSE_TIME)
            .max_by_key(|(_, at)| *at)
            .map(|(user, _)| *user)
    }

    fn clicker(&self, place: Place) -> Option<u32> {
        let click = self.traces.clicks.get(&place);
        click.filter(|(_, at)| at.elapsed() < CAUSE_TIME).map(|(user, _)| *user)
    }

    /// Remembers whose liquid it is.
    fn flows(&mut self, place: Place, user: u32) {
        if self.traces.flows.len() > 4 * MANY {
            self.traces.flows.clear();
        }
        self.traces.flows.insert(place, user);
    }

    /// Whose liquid flows here, and which.
    fn flow_near(&mut self, world: &World, (w, pos): Place) -> Option<(u32, &'static str)> {
        let mut found = None;
        // From above first, never from below.
        for side in [5, 0, 1, 2, 3].map(|side| SIDES[side]) {
            let from = add(pos, side);
            let Some(liquid) = self.block_at(world, from).liquid() else { continue };
            if let Some(user) = self.traces.flows.get(&(w, from)) {
                return Some((*user, liquid));
            }
            found = found.or(Some(liquid));
        }
        let liquid = found?;
        Some((self.store.user(if liquid == "lava" { "#lava" } else { "#water" }), liquid))
    }

    /// Moves what hoppers did to the log. They move one item at a time.
    pub fn log_hoppers(&mut self) {
        let user = self.store.user("#hopper");
        for ((place, added, item), amount) in std::mem::take(&mut self.traces.hoppers) {
            let action = if added { Action::Add } else { Action::Remove };
            self.log(user, action, place, &item, "", amount, Vec::new());
        }
    }
}

fn wait() {
    schedule_delayed_task(2, |server| async move {
        settle(&server, false).await;
        let mut state = state();
        state.traces.waiting = !state.traces.notes.is_empty();
        if state.traces.waiting {
            wait();
        }
    });
}

/// Logs what came of the changes that were noted, all of them if `now`.
pub async fn settle(server: &Server, now: bool) {
    let changes = {
        let mut state = state();
        let state = &mut *state;
        let mut changes = std::mem::take(&mut state.done);
        let mut due: Vec<_> = state
            .traces
            .notes
            .extract_if(|_, note| now || note.at.elapsed() >= note.delay)
            .collect();
        if due.is_empty() && changes.is_empty() {
            return;
        }
        // So that what comes later is newer.
        due.sort_by_key(|(_, note)| note.at);
        let worlds = world::worlds(server);
        for (place, note) in due {
            let Some(world) = worlds.get(state.store.text(place.0)) else { continue };
            if is_loaded(world, place.1) {
                let after = state.block_at(world, place.1);
                changes.push((place, note, after));
            }
        }
        changes
    };
    for (place, note, after) in changes {
        let Note { before, nbt, stacks, user, main, .. } = note;
        let same = if main { before == after } else { before.name == after.name };
        if same || before.name == "minecraft:moving_piston" || after.name == "minecraft:moving_piston" {
            continue;
        }
        let items = watch::count(stacks).await;
        let mut after_nbt = None;
        if after.has_entity()
            && let Some(world) = world::worlds(server).get(state().store.text(place.0))
        {
            after_nbt = world.get_block_entity_nbt(to_host(place.1));
        }
        let mut state = state();
        // Water that rises, or fire that goes out.
        let nothing = |block: &Block| {
            block.is_air() || block.is_fire() || block.is_liquid() && block.property("level") != "0"
        };
        if !nothing(&before) {
            // As if everything was taken out first.
            if before.name != after.name && state.config.item_transactions {
                for (item, amount) in items {
                    state.log(user, Action::Remove, place, &item.id, "", amount as u32, item.nbt);
                }
            }
            let meta = nbt.map(|nbt| strip(&before, &nbt)).unwrap_or_default();
            state.log(user, Action::Break, place, &before.name, &before.state, 1, meta);
        }
        let burnt = after.is_fire() && state.store.user_name(user) == "#fire";
        let level = after.is_liquid() && before.is_liquid() && before.name == after.name;
        if !after.is_air() && !burnt && !level {
            let meta = after_nbt.map(|nbt| strip(&after, &nbt)).unwrap_or_default();
            state.log(user, Action::Place, place, &after.name, &after.state, 1, meta);
        }
    }
}

/// The block entity without its place, and without items that are logged one by one.
pub fn strip(block: &Block, nbt: &[u8]) -> Vec<u8> {
    let Some(mut tag) = Tag::read(nbt) else { return Vec::new() };
    for key in ["x", "y", "z"] {
        tag.remove(key);
    }
    if block.is_container() && !block.name.ends_with("shulker_box") {
        tag.remove("Items");
    }
    tag.write()
}

fn entity_anywhere(server: &Server, id: i32) -> Option<(Entity, World)> {
    let mut worlds = server.get_all_worlds().into_iter();
    worlds.find_map(|world| world.get_entity_by_id(id).map(|entity| (entity, world)))
}

/// Who an entity is in the log.
fn name_of(state: &mut State, server: &Server, entity: &Entity) -> u32 {
    use EntityType as E;
    let name = match entity.get_type() {
        E::Player => {
            if let Some(player) = server.get_player_by_uuid(entity.get_uuid()) {
                return state.player(&player);
            }
            "#entity".to_owned()
        }
        E::Tnt | E::TntMinecart => "#tnt".to_owned(),
        E::EnderDragon | E::DragonFireball => "#enderdragon".to_owned(),
        E::Wither | E::WitherSkull => "#wither".to_owned(),
        kind => format!("#{}", entities::id(kind)),
    };
    state.store.user(&name)
}

/// Handles events that weren't cancelled.
macro_rules! record {
    ($($event:ident($option:ident) |$server:ident, $data:ident, $state:ident| $body:block)*) => {
        $(impl EventHandler<$event> for Recorder {
            async fn handle(&self, $server: Server, event: EventRef<'_, $event>) {
                let Ok($data) = event.get() else { return };
                if $data.cancelled {
                    return;
                }
                _ = &$server;
                let mut guard = state();
                let $state = &mut *guard;
                if $state.config.$option {
                    $body
                }
            }
        })*
        fn register_changes(context: &Context) {
            $(if stringify!($event) != "EntityChangeBlockEvent" || state().config.entity_change {
                context.register_event_handler::<$event, _>(Recorder, EventPriority::Lowest, true);
            })*
        }
    };
}

#[derive(Clone, Copy)]
pub struct Recorder;

record! {
    BlockBreakEvent(block_break) |server, data, state| {
        let world = data.target_world;
        let place = (state.store.word(&world.get_dimension()), from_host(data.block_pos));
        let user = match data.player {
            Some(player) => state.player(&player),
            None => match state.cause(place) {
                Some(user) => user,
                None => return,
            },
        };
        state.breaks(&world, place, user);
    }
    // Something that lost its support.
    BlockDestroyEvent(natural_break) |server, data, state| {
        let world = data.target_world;
        let place = (state.store.word(&world.get_dimension()), from_host(data.block_pos));
        if let Some(user) = state.cause(place) {
            state.breaks(&world, place, user);
        }
    }
    BlockPlaceEvent(block_place) |server, data, state| {
        let world = data.player.get_world();
        let place = (state.store.word(&world.get_dimension()), from_host(data.block_pos));
        let user = state.player(&data.player);
        state.changes(&world, place, user);
        // Doors, beds and tall plants are two blocks.
        for side in SIDES {
            state.note(&world, (place.0, add(place.1, side)), user, false, DELAY);
        }
    }
    BlockBurnEvent(block_burn) |server, data, state| {
        let world = data.target_world;
        let place = (state.store.word(&world.get_dimension()), from_host(data.block_pos));
        let user = state.store.user("#fire");
        state.breaks(&world, place, user);
    }
    BlockFormEvent(liquid_tracking) |server, data, state| {
        let world = data.target_world;
        let place = (state.store.word(&world.get_dimension()), from_host(data.block_pos));
        let near = std::iter::once(place.1).chain(SIDES.map(|side| add(place.1, side)));
        let mut users = near.filter_map(|pos| state.traces.flows.get(&(place.0, pos)).copied());
        if let Some(user) = users.next() {
            state.changes(&world, place, user);
        }
    }
    LeavesDecayEvent(leaf_decay) |server, data, state| {
        let world = data.target_world;
        let place = (state.store.word(&world.get_dimension()), from_host(data.block_pos));
        let user = state.store.user("#decay");
        state.breaks(&world, place, user);
    }
    // Only the block that it flows to is told.
    BlockFromToEvent(block_break) |server, data, state| {
        let world = data.target_world;
        let place = (state.store.word(&world.get_dimension()), from_host(data.to_pos));
        let Some((user, liquid)) = state.flow_near(&world, place) else { return };
        let on = if liquid == "lava" { state.config.lava_flow } else { state.config.water_flow };
        if !on {
            return;
        }
        let nobody = state.store.user_name(user).starts_with('#');
        if !nobody && state.config.liquid_tracking {
            state.flows(place, user);
        }
        let before = state.block_at(&world, place.1);
        // Water that rises. Or without a player, that comes back to where it was.
        if before.is_liquid() {
            return;
        }
        if nobody {
            if state.traces.spread.len() > 4 * MANY {
                state.traces.spread.clear();
            }
            if state.traces.spread.insert(place, liquid) == Some(liquid) && before.is_air() {
                return;
            }
        }
        state.changes(&world, place, user);
    }
    // Only the clicked block is told. The liquid goes into it or next to it.
    PlayerBucketEmptyEvent(buckets) |server, data, state| {
        let world = data.target_world;
        let w = state.store.word(&world.get_dimension());
        let pos = from_host(data.block_pos);
        let user = state.player(&data.player);
        for pos in std::iter::once(pos).chain(SIDES.map(|side| add(pos, side))) {
            state.changes(&world, (w, pos), user);
            if state.config.liquid_tracking {
                state.flows((w, pos), user);
            }
        }
    }
    PlayerBucketFillEvent(buckets) |server, data, state| {
        let world = data.target_world;
        let place = (state.store.word(&world.get_dimension()), from_host(data.block_pos));
        let user = state.player(&data.player);
        state.changes(&world, place, user);
    }
    EntityExplodeEvent(explosions) |server, data, state| {
        let world = data.target_world;
        let w = state.store.word(&world.get_dimension());
        let entity = world.get_entity_by_id(data.entity_id);
        let user = match entity {
            Some(entity) => name_of(state, &server, &entity),
            // Only TNT and minecarts with it are gone before they explode.
            None => state.store.user("#tnt"),
        };
        for pos in data.affected_blocks {
            state.changes(&world, (w, from_host(pos)), user);
            state.loosens(&world, (w, from_host(pos)), user);
        }
    }
    BlockExplodeEvent(explosions) |server, data, state| {
        let world = data.target_world;
        let center = (state.store.word(&world.get_dimension()), from_host(data.block_pos));
        // The bed or anchor is gone already. It was clicked just before.
        let clicked = state.clicked_name(center);
        let user = state.store.user(match clicked {
            Some(name) if name.ends_with("_bed") => "#bed",
            Some(name) if name.ends_with("respawn_anchor") => "#respawn_anchor",
            _ => "#explosion",
        });
        for pos in data.affected_blocks {
            state.changes(&world, (center.0, from_host(pos)), user);
            state.loosens(&world, (center.0, from_host(pos)), user);
        }
    }
    EntityChangeBlockEvent(entity_change) |server, data, state| {
        let pos = from_host(data.block_pos);
        let Some((entity, world)) = entity_anywhere(&server, data.entity_id) else {
            // A block starts to fall, its entity comes next. The world isn't told.
            let falls = |world: &World| is_loaded(world, pos) && Block::at(world, pos).falls();
            let Some(world) = server.get_all_worlds().into_iter().find(falls) else { return };
            if !state.config.block_movement {
                return;
            }
            let place = (state.store.word(&world.get_dimension()), pos);
            let user = match state.cause(place) {
                Some(user) => user,
                None => state.store.user("#gravity"),
            };
            forget(&mut state.traces.falling, Duration::from_secs(60));
            state.traces.falling.insert(data.entity_id, (user, Instant::now()));
            state.breaks(&world, place, user);
            return;
        };
        let place = (state.store.word(&world.get_dimension()), pos);
        let user = if entity.get_type() == EntityType::FallingBlock {
            if !state.config.block_movement {
                return;
            }
            let faller = state.traces.falling.remove(&data.entity_id).map(|(user, _)| user);
            faller.unwrap_or_else(|| state.store.user("#gravity"))
        } else if entity.get_type() == EntityType::Sheep {
            return;
        } else {
            name_of(state, &server, &entity)
        };
        state.breaks(&world, place, user);
    }
    EntityBreakDoorEvent(entity_change) |server, data, state| {
        let Some((entity, world)) = entity_anywhere(&server, data.entity_id) else { return };
        let place = (state.store.word(&world.get_dimension()), from_host(data.block_pos));
        let user = name_of(state, &server, &entity);
        state.breaks(&world, place, user);
    }
    BlockPistonExtendEvent(pistons) |server, data, state| {
        let from = from_host(data.block_pos);
        let blocks = data.blocks.into_iter().map(from_host).collect();
        state.piston(&data.target_world, from, &data.direction, blocks, false);
    }
    BlockPistonRetractEvent(pistons) |server, data, state| {
        let from = from_host(data.block_pos);
        let blocks = data.blocks.into_iter().map(from_host).collect();
        state.piston(&data.target_world, from, &data.direction, blocks, true);
    }
    StructureGrowEvent(tree_growth) |server, data, state| {
        let pos = from_host(data.pos);
        let grows = |world: &World| {
            is_loaded(world, pos) && {
                let block = Block::at(world, pos);
                ["sapling", "propagule", "mushroom", "azalea", "fungus"]
                    .iter()
                    .any(|end| block.name.ends_with(end))
            }
        };
        let Some(world) = server.get_all_worlds().into_iter().find(grows) else { return };
        let place = (state.store.word(&world.get_dimension()), pos);
        let mushroom = Block::at(&world, pos).name.ends_with("mushroom");
        if mushroom && !state.config.mushroom_growth {
            return;
        }
        let user = state.clicker(place).or_else(|| state.store.placer(place.0, pos));
        let user = user
            .unwrap_or_else(|| state.store.user(if mushroom { "#mushroom" } else { "#tree" }));
        let grown = |block: &Block| {
            const PARTS: [&str; 15] = [
                "log", "wood", "leaves", "vine", "roots", "stem", "wart", "shroomlight", "mushroom",
                "propagule", "bee_nest", "dirt", "podzol", "moss", "cocoa",
            ];
            PARTS.iter().any(|part| block.name.contains(part))
        };
        compare(&world, place, [-7, -4, -7], [7, 31, 7], user, grown);
    }
    SpongeAbsorbEvent(buckets) |server, data, state| {
        let world = data.target_world;
        let place = (state.store.word(&world.get_dimension()), from_host(data.block_pos));
        let user = state.cause(place).or_else(|| state.clicker(place));
        let Some(user) = user.or_else(|| state.store.placer(place.0, place.1)) else { return };
        compare(&world, place, [-7; 3], [7; 3], user, Block::is_air);
    }
    BlockDispenseEvent(dispensers) |server, data, state| {
        let pos = from_host(data.block_pos);
        let front = |world: &World| {
            let block = is_loaded(world, pos).then(|| Block::at(world, pos))?;
            let dispenser = block.name.ends_with("dispenser");
            dispenser.then(|| direction(block.property("facing"))).flatten()
        };
        let found =
            server.get_all_worlds().into_iter().find_map(|world| Some((front(&world)?, world)));
        let Some((side, world)) = found else { return };
        let place = (state.store.word(&world.get_dimension()), add(pos, side));
        let user = state.store.user("#dispenser");
        state.changes(&world, place, user);
        if state.config.liquid_tracking && data.item_name.ends_with("bucket") {
            state.flows(place, user);
        }
    }
    PortalCreateEvent(portals) |server, data, state| {
        // The portal of the one who lit it, whose click is known.
        let pos = from_host(data.pos);
        for world in server.get_all_worlds() {
            let w = state.store.word(&world.get_dimension());
            let near = std::iter::once(pos).chain(SIDES.map(|side| add(pos, side)));
            let user = near.filter_map(|pos| state.clicker((w, pos))).next();
            if let Some(user) = user {
                let portal = |block: &Block| block.name == "minecraft:nether_portal";
                compare(&world, (w, pos), [-21, -2, -21], [21, 21, 21], user, portal);
                return;
            }
        }
    }
    SignChangeEvent(sign_text) |server, data, state| {
        let world = data.target_world;
        let place = (state.store.word(&world.get_dimension()), from_host(data.block_pos));
        let user = state.player(&data.player);
        let block = state.block_at(&world, place.1);
        let before = world.get_block_entity_nbt(data.block_pos).unwrap_or_default();
        let lines: Vec<_> = data.lines.iter().map(|line| line.trim()).filter(|l| !l.is_empty()).collect();
        let text = lines.join(" ");
        schedule_delayed_task(2, move |server| async move {
            let mut state = crate::state();
            let worlds = world::worlds(&server);
            let Some(world) = worlds.get(state.store.text(place.0)) else { return };
            let after = world.get_block_entity_nbt(to_host(place.1)).unwrap_or_default();
            let (before, after) = (strip(&block, &before), strip(&block, &after));
            if before == after {
                return;
            }
            let read = |nbt: &[u8]| Tag::read(nbt).unwrap_or(Tag::Compound([].into()));
            let meta = Tag::Compound(
                [("before", read(&before)), ("after", read(&after)), ("text", Tag::Text(text))]
                    .map(|(key, tag)| (key.to_owned(), tag))
                    .into(),
            );
            state.log(user, Action::Sign, place, &block.name, &block.state, 1, meta.write());
        });
    }
    PlayerInteractEvent(block_place) |server, data, state| {
        let Some(pos) = data.clicked_pos.map(from_host) else { return };
        if data.action != InteractAction::RightClickBlock {
            return;
        }
        let world = data.player.get_world();
        let w = state.store.word(&world.get_dimension());
        let user = state.player(&data.player);
        let block = state.block_at(&world, pos);
        forget(&mut state.traces.clicks, CAUSE_TIME);
        state.remember_click((w, pos), user, &block.name);
        if block.is_used() {
            let main_hand = format!("{:?}", data.hand).to_lowercase().contains("right");
            if state.config.player_interactions && main_hand {
                // Doors are logged by their lower half.
                let lower = block.name.ends_with("_door") && block.property("half") == "upper";
                let pos = if lower { add(pos, [0, -1, 0]) } else { pos };
                state.log(user, Action::Click, (w, pos), &block.name, "", 1, Vec::new());
            }
            return;
        }
        // Lighting fires and TNT, stripping logs, making paths, waxing copper, potting plants…
        state.note(&world, (w, pos), user, false, DELAY);
        if let Some(face) = data.clicked_face.and_then(|face| direction(&format!("{face:?}"))) {
            state.remember_click((w, add(pos, face)), user, "");
            state.note(&world, (w, add(pos, face)), user, false, DELAY);
        }
    }
    EntityDamageByEntityEvent(entity_kills) |server, data, state| {
        let shooter = data.shooter_uuid.and_then(|id| server.get_player_by_uuid(id));
        let user = match shooter {
            Some(player) => state.player(&player),
            None => match data.target_world.get_entity_by_id(data.damager_id) {
                Some(entity) => name_of(state, &server, &entity),
                None => return,
            },
        };
        forget(&mut state.traces.hits, Duration::from_secs(10));
        state.traces.hits.insert(data.entity_id, (user, Instant::now()));
    }
    InventoryMoveItemEvent(hopper_transactions) |server, data, state| {
        let w = state.store.word(&data.target_world.get_dimension());
        let item = data.item_id;
        let item = if item.contains(':') { item } else { format!("minecraft:{item}") };
        for (pos, added) in [(data.source_pos, false), (data.target_pos, true)] {
            let pos = from_host(pos);
            // What goes through hoppers themselves isn't logged.
            if !state.block_at(&data.target_world, pos).name.ends_with("hopper") {
                let key = ((w, pos), added, item.clone());
                *state.traces.hoppers.entry(key).or_default() += data.item_amount;
            }
        }
    }
    PlayerChatEvent(player_messages) |server, data, state| {
        state.said(&data.player, Action::Chat, &data.message);
    }
    PlayerCommandPreprocessEvent(player_commands) |server, data, state| {
        let command = format!("/{}", data.command.trim_start_matches('/'));
        let name = command.split(' ').next().unwrap_or_default().to_owned();
        if !state.blacklist.has(&data.player.get_name(), &name) {
            state.said(&data.player, Action::Command, &command);
        }
    }
    PlayerJoinEvent(player_sessions) |server, data, state| {
        let (name, id) = (data.player.get_name(), uuid::to_string(data.player.get_id()));
        let (user, renamed) = state.store.player(&name, &id);
        if renamed && state.config.username_changes {
            state.said(&data.player, Action::Username, &name);
        }
        let place = place_of(state, &data.player);
        state.log(user, Action::Login, place, "", "", 1, Vec::new());
    }
    PlayerLeaveEvent(player_sessions) |server, data, state| {
        let (user, place) = (state.player(&data.player), place_of(state, &data.player));
        state.log(user, Action::Logout, place, "", "", 1, Vec::new());
        state.leave(&uuid::to_string(data.player.get_id()));
    }
}

fn place_of(state: &mut State, player: &Player) -> Place {
    let world = state.store.word(&player.get_world().get_dimension());
    (world, block_of(player.get_position()))
}

impl State {
    fn said(&mut self, player: &Player, action: Action, text: &str) {
        let (user, place) = (self.player(player), place_of(self, player));
        self.log(user, action, place, "", "", 1, text.as_bytes().to_vec());
    }

    fn remember_click(&mut self, place: Place, user: u32, name: &str) {
        self.traces.clicks.insert(place, (user, Instant::now()));
        if name.ends_with("_bed") || name.ends_with("respawn_anchor") {
            self.explosive = Some((place, name.to_owned()));
        }
    }
    fn clicked_name(&self, (w, [x, y, z]): Place) -> Option<&str> {
        let ((world, pos), name) = self.explosive.as_ref()?;
        let near = pos[0].abs_diff(x) + pos[1].abs_diff(y) + pos[2].abs_diff(z) <= 2;
        (*world == w && near && self.clicker((*world, *pos)).is_some()).then_some(name)
    }

    fn piston(&mut self, world: &World, from: Pos, to: &str, blocks: Vec<Pos>, pulls: bool) {
        let Some(side) = direction(to).filter(|_| !blocks.is_empty()) else { return };
        let side = if pulls { side.map(|n| -n) } else { side };
        let w = self.store.word(&world.get_dimension());
        // The same piston moves the same blocks again and again.
        let ids: Vec<_> = blocks.iter().map(|pos| world.get_block_state_id(to_host(*pos))).collect();
        let did = format!("{pulls}{ids:?}");
        let last = self.traces.pistons.get(&(w, from));
        let again = last.is_some_and(|(last, at)| {
            let other = last.starts_with("true") != pulls;
            (*last == did || other && last.contains(&format!("{ids:?}")))
                && at.elapsed() < Duration::from_secs(900)
        });
        if self.traces.pistons.len() > MANY {
            self.traces.pistons.clear();
        }
        self.traces.pistons.insert((w, from), (did, Instant::now()));
        if again {
            return;
        }
        let user = self.store.user("#piston");
        for pos in blocks {
            self.note(world, (w, pos), user, true, PISTON_DELAY);
            self.note(world, (w, add(pos, side)), user, true, PISTON_DELAY);
            self.loosens(world, (w, pos), user);
        }
    }
}

/// Compares everything around `place` with how it will be, for what isn't told block by block.
fn compare(
    world: &World,
    (w, pos): Place,
    min: Pos,
    max: Pos,
    user: u32,
    wanted: impl Fn(&Block) -> bool + Send + 'static,
) {
    let all = move || {
        let y = move |x, z| (min[1]..=max[1]).map(move |y| add(pos, [x, y, z]));
        (min[0]..=max[0]).flat_map(move |x| (min[2]..=max[2]).flat_map(move |z| y(x, z)))
    };
    let look = move |world: &World| -> Vec<u16> {
        let read = |pos| if is_loaded(world, pos) { world.get_block_state_id(to_host(pos)) } else { 0 };
        all().map(read).collect()
    };
    let before = look(world);
    schedule_delayed_task(2, move |server| async move {
        let mut state = crate::state();
        let worlds = world::worlds(&server);
        let Some(world) = worlds.get(state.store.text(w)) else { return };
        for ((pos, old), new) in all().zip(before).zip(look(world)) {
            let (old_block, block) = (state.block(old), state.block(new));
            if old == new || !wanted(&block) {
                continue;
            }
            if !old_block.is_air() && !old_block.is_fire() {
                let (name, properties) = (&old_block.name, &old_block.state);
                state.log(user, Action::Break, (w, pos), name, properties, 1, Vec::new());
            }
            if !block.is_air() {
                state.log(user, Action::Place, (w, pos), &block.name, &block.state, 1, Vec::new());
            }
        }
    });
}

/// It can't be cancelled.
impl EventHandler<EntityDeathEvent> for Recorder {
    async fn handle(&self, server: Server, event: EventRef<'_, EntityDeathEvent>) {
        let Ok(data) = event.get() else { return };
        let mut guard = state();
        let state = &mut *guard;
        let Some((user, at)) = state.traces.hits.remove(&data.entity_id) else { return };
        if !state.config.entity_kills || at.elapsed() > Duration::from_secs(10) {
            return;
        }
        let Some((entity, world)) = entity_anywhere(&server, data.entity_id) else { return };
        let place = (state.store.word(&world.get_dimension()), block_of(entity.get_position()));
        let kind = entity.get_type();
        let killed = (kind == EntityType::Player)
            .then(|| server.get_player_by_uuid(entity.get_uuid()))
            .flatten();
        let name = killed.map(|player| player.get_name().into_bytes()).unwrap_or_default();
        let id = format!("minecraft:{}", entities::id(kind));
        state.log(user, Action::Kill, place, &id, "", 1, name);
    }
}

pub fn register(context: &Context) {
    register_changes(context);
    context.register_event_handler::<EntityDeathEvent, _>(Recorder, EventPriority::Lowest, true);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chests_are_stored_without_their_items() {
        let tag = |keys: &[&str]| {
            Tag::Compound(keys.iter().map(|key| ((*key).to_owned(), Tag::Int(1))).collect())
        };
        let nbt = tag(&["x", "y", "z", "id", "Items"]).write();
        let block = |name: &str| Block { name: format!("minecraft:{name}"), state: String::new() };
        assert_eq!(strip(&block("chest"), &nbt), tag(&["id"]).write());
        assert_eq!(strip(&block("red_shulker_box"), &nbt), tag(&["id", "Items"]).write());
    }
}
