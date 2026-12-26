//! Works out who took what from containers, and put what in.

use std::collections::HashMap;

use pumpkin_plugin_api::{
    Context, ItemStack, Player, Server, World,
    events::{
        EventHandler, EventPriority, EventRef, InventoryClickEvent, InventoryCloseEvent,
        InventoryDragEvent, InventoryOpenEvent,
    },
    scheduler::schedule_delayed_task,
    uuid,
};

use crate::{
    nbt::Item,
    record::{Place, Recorder},
    state,
    store::Action,
    world::{self, Block, Pos},
};

pub type Counts = HashMap<Item, i64>;

/// How often open containers are compared with how they were, in ticks.
const POLL_TICKS: u64 = 5;

struct Viewer {
    id: String,
    user: u32,
    player: Player,
    inventory: Counts,
}

/// A container that someone has open.
pub struct Watch {
    world: World,
    halves: Vec<Pos>,
    contents: Counts,
    viewers: Vec<Viewer>,
    /// Whether hoppers or the container itself change it too.
    shared: bool,
    /// The number of the latest look at it.
    look: u64,
    /// A rollback changed it, nobody took that.
    pub reset: bool,
}

#[derive(Default)]
pub struct Watches {
    pub open: HashMap<Place, Watch>,
    looks: u64,
    polling: bool,
}

pub async fn count(stacks: Vec<ItemStack>) -> Counts {
    let mut counts = Counts::new();
    for stack in stacks {
        *counts.entry(Item::of(&stack).await).or_default() += i64::from(stack.get_count().await);
    }
    counts
}

/// Everything the player could have put an item from a container into.
fn carried(player: &Player) -> Vec<ItemStack> {
    let inventory = player.get_inventory();
    let main = inventory.as_inventory();
    (0..36)
        .filter_map(|slot| main.get_item(slot))
        .chain(inventory.get_off_hand())
        .chain(inventory.get_cursor_item())
        .collect()
}

fn get(counts: &Counts, key: &Item) -> i64 {
    counts.get(key).copied().unwrap_or(0)
}

/// Splits what changed between the players who have the container open. Gives how much of what each
/// of them took, by their number, or put in if it's negative.
///
/// Alone, a player gets the whole difference, which also covers items thrown straight out of the
/// container. Otherwise each player gets what reached their inventory. The rest is nobody's.
fn split(
    before: &Counts,
    after: &Counts,
    inventories: &[(&Counts, &Counts)],
    shared: bool,
) -> Vec<(Option<usize>, Item, i64)> {
    let mut moved = Vec::new();
    let mut keys: Vec<&Item> = before.keys().chain(after.keys()).collect();
    keys.sort();
    keys.dedup();
    for key in keys {
        let mut gone = get(before, key) - get(after, key);
        if inventories.len() == 1 && !shared {
            if gone != 0 {
                moved.push((Some(0), key.clone(), gone));
            }
            continue;
        }
        for (viewer, (old, new)) in inventories.iter().enumerate() {
            let gained = get(new, key) - get(old, key);
            let share = if gone > 0 { gained.clamp(0, gone) } else { gained.clamp(gone, 0) };
            if share != 0 {
                moved.push((Some(viewer), key.clone(), share));
                gone -= share;
            }
        }
        // Hoppers are logged on their own, and furnaces aren't.
        if gone != 0 && !shared {
            moved.push((None, key.clone(), gone));
        }
    }
    moved
}

/// Compares a container with how it was and logs the difference.
///
/// An item on someone's cursor may only be moving to another slot. Unless `now` is set, this waits
/// until nobody holds one.
async fn look(place: Place, now: bool) {
    let (number, stacks, carrying) = {
        let mut state = state();
        state.watches.looks += 1;
        let number = state.watches.looks;
        let Some(watch) = state.watches.open.get(&place) else { return };
        let holds = |v: &Viewer| v.player.get_inventory().get_cursor_item().is_some();
        if !now && watch.viewers.iter().any(holds) {
            return;
        }
        // The items of a broken container are logged with it.
        let Some(stacks) = world::contents(&watch.world, &watch.halves) else { return };
        let carrying: Vec<_> =
            watch.viewers.iter().map(|v| (v.id.clone(), carried(&v.player))).collect();
        (number, stacks, carrying)
    };
    let contents = count(stacks).await;
    let mut inventories = HashMap::new();
    for (id, stacks) in carrying {
        inventories.insert(id, count(stacks).await);
    }

    let mut state = state();
    let state = &mut *state;
    let Some(watch) = state.watches.open.get_mut(&place) else { return };
    // Another look can finish first. If someone opened it meanwhile, that took a look too.
    if number < watch.look || watch.viewers.iter().any(|v| !inventories.contains_key(&v.id)) {
        return;
    }
    let moved = if std::mem::take(&mut watch.reset) {
        Vec::new()
    } else {
        let pairs: Vec<_> = watch.viewers.iter().map(|v| (&v.inventory, &inventories[&v.id])).collect();
        split(&watch.contents, &contents, &pairs, watch.shared)
    };
    let users: Vec<_> = watch.viewers.iter().map(|v| v.user).collect();
    watch.contents = contents;
    watch.look = number;
    for viewer in &mut watch.viewers {
        viewer.inventory = inventories.remove(&viewer.id).unwrap_or_default();
    }
    if !state.config.item_transactions {
        return;
    }
    for (viewer, item, taken) in moved {
        let user = viewer.map_or_else(|| state.store.user("#unknown"), |viewer| users[viewer]);
        let action = if taken > 0 { Action::Remove } else { Action::Add };
        let amount = taken.unsigned_abs() as u32;
        state.log(user, action, place, &item.id, "", amount, item.nbt);
    }
}

/// Looks at everything that is open, before the log is read.
pub async fn look_at_all() {
    let open: Vec<Place> = state().watches.open.keys().copied().collect();
    for place in open {
        look(place, false).await;
    }
}

fn poll() {
    schedule_delayed_task(POLL_TICKS, |_| async {
        look_at_all().await;
        let mut state = state();
        state.watches.polling = !state.watches.open.is_empty();
        if state.watches.polling {
            poll();
        }
    });
}

fn opened_by(player: &str) -> Option<Place> {
    let state = state();
    let mut open = state.watches.open.iter();
    open.find(|(_, w)| w.viewers.iter().any(|v| v.id == player)).map(|(place, _)| *place)
}

/// The player no longer has it open.
async fn close(player: &str) {
    let Some(place) = opened_by(player) else { return };
    look(place, true).await;
    let mut state = state();
    if let Some(watch) = state.watches.open.get_mut(&place) {
        watch.viewers.retain(|v| v.id != player);
        if watch.viewers.is_empty() {
            state.watches.open.remove(&place);
        }
    }
}

impl EventHandler<InventoryOpenEvent> for Recorder {
    async fn handle(&self, _server: Server, event: EventRef<'_, InventoryOpenEvent>) {
        let Ok(data) = event.get() else { return };
        let Some(pos) = data.block_pos.filter(|_| !data.cancelled) else { return };
        let world = data.target_world;
        let halves = world::container(&world, world::from_host(pos));
        let Some(first) = halves.first().copied() else { return };
        let player = data.player;
        let id = uuid::to_string(player.get_id());
        close(&id).await;
        let place = (state().store.word(&world.get_dimension()), first);
        // Whatever is missing so far was taken by the players already there.
        look(place, true).await;

        let Some(stacks) = world::contents(&world, &halves) else { return };
        let carrying = carried(&player);
        let (contents, inventory) = (count(stacks).await, count(carrying).await);
        let hopper = |pos: &Pos| {
            let mut near = world::SIDES.iter().map(|side| Block::at(&world, world::add(*pos, *side)));
            near.any(|block| block.name.ends_with("hopper"))
        };
        let shared = halves.iter().any(hopper) || Block::at(&world, first).is_working();
        let mut state = state();
        let user = state.player(&player);
        state.watches.looks += 1;
        let look = state.watches.looks;
        let watch = state.watches.open.entry(place).or_insert_with(|| Watch {
            world,
            halves,
            contents,
            viewers: Vec::new(),
            shared,
            look,
            reset: false,
        });
        watch.viewers.push(Viewer { id, user, player, inventory });
        if !std::mem::replace(&mut state.watches.polling, true) {
            poll();
        }
    }
}

impl EventHandler<InventoryCloseEvent> for Recorder {
    async fn handle(&self, _server: Server, event: EventRef<'_, InventoryCloseEvent>) {
        if let Ok(data) = event.get() {
            close(&uuid::to_string(data.player.get_id())).await;
        }
    }
}

impl EventHandler<InventoryClickEvent> for Recorder {
    async fn handle(&self, _server: Server, event: EventRef<'_, InventoryClickEvent>) {
        let Ok(data) = event.get() else { return };
        // The click hasn't moved anything yet, so this sees what the one before it did.
        if let Some(place) = opened_by(&uuid::to_string(data.player.get_id())) {
            look(place, false).await;
        }
    }
}

impl EventHandler<InventoryDragEvent> for Recorder {
    async fn handle(&self, _server: Server, event: EventRef<'_, InventoryDragEvent>) {
        let Ok(data) = event.get() else { return };
        if let Some(place) = opened_by(&uuid::to_string(data.player.get_id())) {
            look(place, false).await;
        }
    }
}

pub fn register(context: &Context) {
    let last = || EventPriority::Lowest;
    context.register_event_handler::<InventoryOpenEvent, _>(Recorder, last(), true);
    context.register_event_handler::<InventoryCloseEvent, _>(Recorder, last(), true);
    context.register_event_handler::<InventoryClickEvent, _>(Recorder, last(), true);
    context.register_event_handler::<InventoryDragEvent, _>(Recorder, last(), true);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str) -> Item {
        Item { id: id.to_owned(), nbt: Vec::new() }
    }
    fn counts(items: &[(&str, i64)]) -> Counts {
        items.iter().map(|(id, n)| (item(id), *n)).collect()
    }

    #[test]
    fn alone_the_whole_difference_counts() {
        let (before, after) = (counts(&[("a", 5), ("b", 1)]), counts(&[("a", 2), ("c", 4)]));
        let empty = Counts::new();
        let moved = split(&before, &after, &[(&empty, &empty)], false);
        assert_eq!(moved, [(Some(0), item("a"), 3), (Some(0), item("b"), 1), (Some(0), item("c"), -4)]);
    }

    #[test]
    fn together_everyone_gets_what_they_carry() {
        let (before, after) = (counts(&[("a", 10)]), counts(&[]));
        let (none, six, three) = (Counts::new(), counts(&[("a", 6)]), counts(&[("a", 3)]));
        let moved = split(&before, &after, &[(&none, &six), (&none, &three)], false);
        assert_eq!(moved, [(Some(0), item("a"), 6), (Some(1), item("a"), 3), (None, item("a"), 1)]);
        // A furnace burns what is missing.
        let moved = split(&before, &after, &[(&none, &three)], true);
        assert_eq!(moved, [(Some(0), item("a"), 3)]);
    }
}
