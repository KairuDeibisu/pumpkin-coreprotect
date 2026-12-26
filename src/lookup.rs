//! `/co lookup` and the inspector.

use std::collections::HashSet;

use pumpkin_plugin_api::{
    Context, Server,
    events::{
        BlockBreakEvent, BlockPlaceEvent, EventHandler, EventPriority, EventRef,
        PlayerBucketEmptyEvent, PlayerBucketFillEvent, PlayerInteractEvent,
    },
    host::event::InteractAction,
    scheduler::schedule_delayed_task,
};

use crate::{
    nbt::{Item, Tag},
    params::{Params, ago, passes},
    record::{Place, settle},
    state,
    store::{Action, Area, Filter, Found, Row, Search, now},
    text::{Text, User, amount, clean, is_inspecting, may, text},
    watch,
    world::{self, Block, Pos, add, direction, from_host},
};

/// How many rows of the index are looked at in one tick.
const BUDGET: usize = 10_000;

/// The rows that a lookup found, for its other pages.
pub struct Results {
    ids: Vec<u64>,
    /// Where it was, for the inspector.
    at: Option<(&'static str, Place)>,
    /// Whether to say what kind of action each row is.
    all: bool,
    pub rows: usize,
}

/// Searches without holding up the server, then goes on with what was found.
pub fn hunt<F, Fut>(server: Server, mut search: Search, then: F)
where
    F: FnOnce(Server, Vec<Found>) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + 'static,
{
    schedule_delayed_task(1, move |_| async move {
        let done = state().store.advance(&mut search, BUDGET);
        match done {
            Ok(true) => then(server, search.found).await,
            Ok(false) => hunt(server, search, then),
            Err(e) => {
                tracing::error!("The log could not be read: {e}");
                then(server, Vec::new()).await;
            }
        }
    });
}

/// Logs everything that is still open, so that it can be found.
pub async fn catch_up(server: &Server) {
    settle(server, false).await;
    watch::look_at_all().await;
    let mut state = state();
    state.log_hoppers();
    state.write(false);
}

/// Makes a filter of the parameters, or says what is wrong with them.
pub fn filter(user: &User, server: &Server, params: &Params, radius: Option<crate::params::Radius>) -> Result<Filter, String> {
    let mut state = state();
    let time = now();
    let mut filter = Filter {
        actions: params.actions.clone(),
        from: if params.time.start == 0 { 0 } else { time.saturating_sub(params.time.start) },
        until: (params.time.end > 0).then(|| time.saturating_sub(params.time.end)),
        ..Filter::default()
    };
    for name in params.users.iter().filter(|name| *name != "#global") {
        let known = state.store.find_user(name);
        let known = known.or_else(|| name.starts_with('#').then(|| state.store.user(name)));
        filter.users.insert(known.ok_or_else(|| format!("User \"{}\" not found.", clean(name)))?);
    }
    for name in &params.include {
        filter.kinds.insert(kind(&mut state, name)?);
    }
    for name in &params.exclude {
        let known = state.store.find_user(name);
        match known.or_else(|| name.starts_with('#').then(|| state.store.user(name))) {
            Some(known) => _ = filter.not_users.insert(known),
            None => _ = filter.not_kinds.insert(kind(&mut state, name)?),
        }
    }
    let here = user.player.as_ref().map(|p| (p.get_world().get_dimension(), p.get_position()));
    let named = match &params.world {
        Some(name) if matches!(name.as_str(), "worldedit" | "we") => {
            return Err("WorldEdit selection not found.".into());
        }
        Some(name) => {
            let found = world::worlds(server).into_keys().find(|world| is_world(world, name));
            Some(found.ok_or_else(|| format!("World \"{}\" not found.", clean(name)))?)
        }
        None => None,
    };
    if let Some(world) = &named {
        filter.world = Some(state.store.word(world));
    }
    if let Some(radius) = radius {
        let world = named.or_else(|| here.as_ref().map(|(world, _)| world.clone()));
        let world = world.ok_or("Please specify a valid world.")?;
        let y = here.as_ref().map_or(64.0, |(_, position)| position.1);
        let center = params.center.map(|(x, own_y, z)| (x, own_y.unwrap_or(y), z));
        let (x, y, z) = center
            .or_else(|| here.map(|(_, position)| position))
            .ok_or("Please enter a valid radius.")?;
        let around = |n: f64, r: i32| {
            let n = n.floor() as i32;
            (n.saturating_sub(r), n.saturating_add(r))
        };
        let (x, z) = (around(x, radius.x), around(z, radius.z));
        let y = radius.y.map_or((i32::MIN, i32::MAX), |r| around(y, r));
        filter.world = Some(state.store.word(&world));
        filter.area = Some(Area { min: [x.0, y.0, z.0], max: [x.1, y.1, z.1] });
    }
    Ok(filter)
}

pub fn is_world(dimension: &str, name: &str) -> bool {
    let plain = dimension.strip_prefix("minecraft:").unwrap_or(dimension);
    let bukkit = match plain {
        "overworld" => "world",
        "the_nether" => "world_nether",
        "the_end" => "world_the_end",
        _ => dimension,
    };
    [dimension, plain, bukkit, plain.trim_start_matches("the_")].contains(&name)
}

/// A block, item or entity.
fn kind(state: &mut crate::State, name: &str) -> Result<u32, String> {
    let id = if name.contains(':') { name.to_owned() } else { format!("minecraft:{name}") };
    if let Some(known) = state.store.known_word(&id) {
        return Ok(known);
    }
    let item = Item { id: id.clone(), nbt: Vec::new() };
    let plain = id.strip_prefix("minecraft:").unwrap_or(&id);
    let exists = crate::entities::from_id(plain).is_some()
        || Block { name: id.clone(), state: String::new() }.id().is_some()
        || item.stack(1).is_some();
    if exists { Ok(state.store.word(&id)) } else {
        Err(format!("\"{}\" is an invalid block/entity name.", clean(name)))
    }
}

/// `/co lookup` with parameters.
pub async fn run(user: User, server: Server, params: Params) {
    let max = state().config.max_radius;
    let radius = params.radius;
    if params.flags.summary || params.flags.preview {
        let flag = if params.flags.summary { "#summary" } else { "#preview" };
        return user.tell(&format!("\"{flag}\" is not a supported parameter."));
    }
    if params.users.is_empty() && params.include.is_empty() && radius.is_none() {
        let what = if params.world.is_some() || params.global { "block" } else { "radius" };
        return user.tell(&format!("Please specify a user or {what} to lookup."));
    }
    if params.time.start == 0 && radius.is_none() {
        return user.tell("Please specify the amount of time to lookup.");
    }
    if let Some(radius) = radius.filter(|radius| max > 0 && radius.largest() > max) {
        _ = radius;
        user.tell(&format!("The maximum lookup radius is {max}."));
        return user.tell("Don't specify a radius to do a global lookup.");
    }
    let mut filter = match filter(&user, &server, &params, radius) {
        Ok(filter) => filter,
        Err(problem) => return user.tell(&problem),
    };
    let all = filter.actions.is_empty();
    if all {
        use Action::*;
        filter.actions = vec![Break, Place, Kill, Remove, Add];
    }
    user.tell("Lookup searching. Please wait...");
    catch_up(&server).await;
    let search = state().store.search(filter);
    let Params { filter: texts, flags, .. } = params;
    hunt(server, search, move |_, found| async move {
        let mut ids: Vec<u64> = found.iter().map(|found| found.id).collect();
        if !texts.is_empty() {
            let state = state();
            let mut left = Vec::new();
            // In parts, as chat may be long.
            for part in ids.chunks(1000) {
                let rows = state.store.rows(part).unwrap_or_default();
                let wanted = rows.iter().filter(|(_, row)| passes(&texts, &message(row)));
                left.extend(wanted.map(|(id, _)| *id));
            }
            ids = left;
        }
        if flags.count {
            return user.tell(&format!("{} found.", amount(ids.len() as u64, "row", "rows")));
        }
        let results = Results { ids, at: None, all, rows: 4 };
        state().results.insert(user.key.clone(), results);
        page(&user, 1, None);
    });
}

/// What someone wrote.
fn message(row: &Row) -> String {
    if row.action == Action::Sign {
        let text = Tag::read(&row.meta);
        return match text.as_ref().and_then(|tag| tag.get("text")) {
            Some(Tag::Text(text)) => text.clone(),
            _ => String::new(),
        };
    }
    String::from_utf8_lossy(&row.meta).into_owned()
}

/// Shows a page of the last lookup.
pub fn page(user: &User, page: usize, rows: Option<usize>) {
    let mut state = state();
    let state = &mut *state;
    let Some(results) = state.results.get_mut(&user.key) else {
        return user.tell("No previous lookup data found.");
    };
    if let Some(rows) = rows {
        results.rows = rows.min(100);
    }
    let count = results.ids.len();
    let pages = count.div_ceil(results.rows);
    let start = (page - 1).saturating_mul(results.rows);
    if count == 0 {
        return user.tell(&match results.at {
            None => "No results found.".to_owned(),
            Some((title, _)) => {
                let what = match title {
                    "Container Transactions" => "transactions",
                    "Player Interactions" => "interactions",
                    "Sign Messages" => "messages",
                    _ => "data",
                };
                format!("No {what} found at this location.")
            }
        });
    }
    if start >= count {
        return user.tell("No results found for that page.");
    }
    let ids = &results.ids[start..count.min(start + results.rows)];
    let rows = state.store.rows(ids).unwrap_or_default();
    let time = now();
    user.send(match results.at {
        None => text("§f----- §3CoreProtect§f | §3Lookup Results§f -----"),
        Some((title, (world, pos))) => {
            text(&format!("§f----- §3{title}§f ----- ")).add(coordinates(state.store.text(world), pos, false))
        }
    });
    for (_, row) in &rows {
        user.send(line(&state.store, row, time));
        let places = matches!(row.action, Action::Chat | Action::Command | Action::Username);
        if results.at.is_none() && !places {
            let kind = match row.action {
                _ if !results.all => "",
                Action::Kill => " §7(a:kill)",
                Action::Remove | Action::Add => " §7(a:container)",
                _ => " §7(a:block)",
            };
            let width = 50 + 6 * ago(row.time, time).chars().filter(char::is_ascii_digit).count();
            let padding = " ".repeat(width.div_ceil(4));
            let place = coordinates(state.store.text(row.world), [row.x, row.y, row.z], true);
            user.send(text(&format!("{padding}§7^ ")).add(place).add(text(kind)));
        }
    }
    if pages > 1 {
        user.send(text("§f-----"));
        user.send(navigation(page, pages));
    }
}

fn plain(id: &str) -> &str {
    id.strip_prefix("minecraft:").unwrap_or(id)
}

fn line(store: &crate::store::Store, row: &Row, time: u64) -> Text {
    let who = clean(store.user_name(row.user));
    let struck = if row.rolled_back { "§m" } else { "" };
    let when = text(&format!("§7{} ago", ago(row.time, time))).hover(&format!("§7{}", date(row.time)));
    let id = store.text(row.kind);
    let (sign, verb) = match row.action {
        Action::Place => ("§a+", "placed"),
        Action::Break => ("§c-", "broke"),
        Action::Kill => ("§c-", "killed"),
        Action::Click => ("§f-", "clicked"),
        Action::Add => ("§a+", "added"),
        Action::Remove => ("§c-", "removed"),
        Action::Login => return when.add(text(&format!(" §a+ §3{who}§f logged in."))),
        Action::Logout => return when.add(text(&format!(" §c- §3{who}§f logged out."))),
        Action::Username => {
            let name = clean(&message(row));
            return when.add(text(&format!(" §f- §3{who}§f logged in as §3{name}§f.")));
        }
        Action::Chat | Action::Command | Action::Sign => {
            return when.add(text(&format!(" §f- §3{who}: §f{}", clean(&message(row)))));
        }
    };
    let count = match row.action {
        Action::Add | Action::Remove => format!("x{} ", row.amount),
        _ => String::new(),
    };
    let killed = message(row);
    let target = if row.action == Action::Kill && !killed.is_empty() { &killed } else { plain(id) };
    let mut details = Vec::new();
    if matches!(row.action, Action::Add | Action::Remove) {
        let item = Item { id: id.to_owned(), nbt: row.meta.clone() };
        details.extend(item.details().into_iter().map(|detail| format!("§7{detail}")));
    }
    details.push(format!("§7Type: §f{id}"));
    if !store.text(row.state).is_empty() {
        details.push(format!("§7Data: §f{}", store.text(row.state)));
    }
    if row.rolled_back {
        details.push("§7Rolled back: yes".to_owned());
    }
    when.add(text(&format!(" {sign} §3{struck}{who}§f{struck} {verb} {count}")))
        .add(text(&format!("§3{struck}{}", clean(target))).hover(&details.join("\n")))
        .add(text("§f."))
}

/// They teleport there when clicked.
fn coordinates(world: &str, [x, y, z]: Pos, with_world: bool) -> Text {
    let (italic, name) = if with_world { ("§o", format!("/{}", plain(world))) } else { ("", String::new()) };
    text(&format!("§7{italic}(x{x}/y{y}/z{z}{name})"))
        .run(&format!("/co teleport {} {x}.5 {y} {z}.5", plain(world)))
}

fn navigation(page: usize, pages: usize) -> Text {
    let link = |to: usize, label: &str| text(label).run(&format!("/co l {to}"));
    let mut line = text("§f");
    if page > 1 {
        line = line.add(link(page - 1, "§f◀ "));
    }
    line = line.add(text(&format!("§3Page §f{page}/{pages}")));
    line = line.add(if page < pages { link(page + 1, "§f ▶ ") } else { text(" ") });
    let shown = shown_pages(page, pages);
    line = line.add(text("§7("));
    let mut last = 0;
    for number in shown {
        if last > 0 {
            line = line.add(text(if number > last + 1 { " §7... " } else { " §7| " }));
        }
        line = line.add(if number == page {
            text(&format!("§f§n{number}"))
        } else {
            link(number, &format!("§f{number}"))
        });
        last = number;
    }
    line.add(text("§7)"))
}

/// The first and last page, and some around the current one.
fn shown_pages(page: usize, pages: usize) -> Vec<usize> {
    let start = page.saturating_sub(2).min(pages.saturating_sub(5)).max(1);
    let end = (page + 2).max(6).min(pages);
    let mut shown: Vec<_> = (start..=end).collect();
    if start > 1 {
        shown.insert(0, 1);
    }
    if end < pages {
        shown.push(pages);
    }
    shown
}

/// Seconds since 1970 as a date.
fn date(time: u64) -> String {
    let (days, rest) = (time / 86_400, time % 86_400);
    // Howard Hinnant's civil_from_days, with years that begin in March.
    let days = days + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + u64::from(month <= 2);
    let (hour, minute, second) = (rest / 3600, rest / 60 % 60, rest % 60);
    format!("{year}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02} UTC")
}

/// Looks up what happened at one block.
async fn inspect(user: User, server: Server, title: &'static str, places: Vec<Place>) {
    let actions: &[Action] = match title {
        "Container Transactions" => &[Action::Remove, Action::Add],
        "Player Interactions" => &[Action::Click],
        "Sign Messages" => &[Action::Sign],
        _ => &[Action::Break, Action::Place],
    };
    let Some(first) = places.first().copied() else { return };
    let corner = |pick: fn(i32, i32) -> i32| {
        places.iter().map(|(_, pos)| *pos).reduce(|a, b| [0, 1, 2].map(|i| pick(a[i], b[i])))
    };
    let (Some(min), Some(max)) = (corner(i32::min), corner(i32::max)) else { return };
    catch_up(&server).await;
    let search = state().store.search(Filter {
        actions: actions.to_vec(),
        world: Some(first.0),
        area: Some(Area { min, max }),
        users: HashSet::new(),
        ..Filter::default()
    });
    hunt(server, search, move |_, found| async move {
        let ids = found.iter().map(|found| found.id).collect();
        let results = Results { ids, at: Some((title, first)), all: false, rows: 7 };
        state().results.insert(user.key.clone(), results);
        page(&user, 1, None);
    });
}

#[derive(Clone, Copy)]
struct Inspector;

impl EventHandler<PlayerInteractEvent> for Inspector {
    async fn handle(&self, server: Server, event: EventRef<'_, PlayerInteractEvent>) {
        let Ok(data) = event.get() else { return };
        if !is_inspecting(&data.player) || !may(&data.player, "inspect") {
            return;
        }
        let Some(pos) = data.clicked_pos.map(from_host) else { return };
        let world = data.player.get_world();
        let block = Block::at(&world, pos);
        let w = state().store.word(&world.get_dimension());
        let main_hand = format!("{:?}", data.hand).to_lowercase().contains("right");
        match data.action {
            InteractAction::LeftClickBlock => {
                // Two high plants, doors and beds are logged by both halves. Both are the same.
                _ = event.update(|e| e.cancelled = true);
                inspect(User::player(data.player), server, "CoreProtect", vec![(w, pos)]).await;
            }
            InteractAction::RightClickBlock => {
                let halves = world::container(&world, pos);
                let (title, places) = if block.name.ends_with("sign") {
                    ("Sign Messages", vec![pos])
                } else if !halves.is_empty() {
                    ("Container Transactions", halves)
                } else if block.is_used() {
                    let upper = block.name.ends_with("_door") && block.property("half") == "upper";
                    ("Player Interactions", vec![if upper { add(pos, [0, -1, 0]) } else { pos }])
                } else {
                    let face = data.clicked_face.and_then(|face| direction(&format!("{face:?}")));
                    ("CoreProtect", vec![add(pos, face.unwrap_or_default())])
                };
                _ = event.update(|e| e.cancelled = true);
                if main_hand {
                    let places = places.into_iter().map(|pos| (w, pos)).collect();
                    inspect(User::player(data.player), server, title, places).await;
                }
            }
            _ => {}
        }
    }
}

/// Nothing changes while inspecting.
macro_rules! hold {
    ($($event:ident |$data:ident| $player:expr;)*) => {
        $(impl EventHandler<$event> for Inspector {
            async fn handle(&self, _server: Server, event: EventRef<'_, $event>) {
                let Ok($data) = event.get() else { return };
                if $player.is_some_and(|player| is_inspecting(player) && may(player, "inspect")) {
                    _ = event.update(|e| e.cancelled = true);
                }
            }
        })*
    };
}
hold! {
    BlockBreakEvent |data| data.player.as_ref();
    BlockPlaceEvent |data| Some(&data.player);
    PlayerBucketEmptyEvent |data| Some(&data.player);
    PlayerBucketFillEvent |data| Some(&data.player);
}

pub fn register(context: &Context) {
    let first = || EventPriority::Highest;
    context.register_event_handler::<PlayerInteractEvent, _>(Inspector, first(), true);
    context.register_event_handler::<BlockBreakEvent, _>(Inspector, first(), true);
    context.register_event_handler::<BlockPlaceEvent, _>(Inspector, first(), true);
    context.register_event_handler::<PlayerBucketEmptyEvent, _>(Inspector, first(), true);
    context.register_event_handler::<PlayerBucketFillEvent, _>(Inspector, first(), true);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(date(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(date(951_827_696), "2000-02-29 12:34:56 UTC");
        assert_eq!(date(1_798_217_999), "2026-12-25 16:59:59 UTC");
    }

    #[test]
    fn page_numbers() {
        assert_eq!(shown_pages(1, 3), [1, 2, 3]);
        assert_eq!(shown_pages(1, 20), [1, 2, 3, 4, 5, 6, 20]);
        assert_eq!(shown_pages(10, 20), [1, 8, 9, 10, 11, 12, 20]);
        assert_eq!(shown_pages(20, 20), [1, 15, 16, 17, 18, 19, 20]);
    }

    #[test]
    fn worlds_by_any_name() {
        for name in ["minecraft:the_nether", "the_nether", "nether", "world_nether"] {
            assert!(is_world("minecraft:the_nether", name), "{name}");
        }
        assert!(is_world("minecraft:overworld", "world") && !is_world("minecraft:overworld", "nether"));
    }
}
