//! `/co`

use pumpkin_plugin_api::{
    Context, Server,
    command::{
        Arg, ArgumentType, Command, CommandContext, CommandError, CommandNode, CommandSender,
        ConsumedArgs, StringType,
    },
    commands::{CommandHandler, CommandRequirement},
};

use crate::{
    lookup::{self, catch_up, filter, hunt},
    params::{self, Params, Problem, Radius},
    rollback::{self, word},
    state,
    store::{Action, now},
    text::{NAMESPACE, User, amount, clean, grouped, plural, text},
    world,
};

/// The parts of the command with their other names. Only the first is given to clients.
const COMMANDS: [(&str, &[&str], &str); 15] = [
    ("help", &[], "help"),
    ("inspect", &["i", "inspector"], "inspect"),
    ("lookup", &["l"], "lookup"),
    ("rollback", &["rb", "ro"], "rollback"),
    ("restore", &["rs", "re"], "restore"),
    ("purge", &[], "purge"),
    ("reload", &[], "reload"),
    ("status", &["stats", "version"], "status"),
    ("near", &[], "lookup.near"),
    ("undo", &[], "rollback"),
    ("apply", &[], "rollback"),
    ("cancel", &[], "rollback"),
    ("teleport", &["tp"], "teleport"),
    ("page", &["pg"], "lookup"),
    ("consumer", &[], "consumer"),
];

struct Handler(&'static str);

impl CommandHandler for Handler {
    async fn handle(
        &self,
        sender: CommandSender,
        server: Server,
        args: ConsumedArgs,
    ) -> Result<i32, CommandError> {
        let rest = match args.get_value("arguments") {
            Arg::Simple(text) | Arg::Msg(text) => text,
            _ => String::new(),
        };
        run(User::sender(sender), server, self.0, &rest).await;
        Ok(1)
    }
}

/// Hides the parts of the command that the player may not use.
struct Allowed(&'static str);

impl CommandRequirement for Allowed {
    async fn allows(&self, sender: CommandSender, _: Server, _: CommandContext) -> bool {
        allowed(&User::sender(sender), self.0)
    }
}

fn find(name: &str) -> Option<(&'static str, &'static str)> {
    let found = COMMANDS.iter().find(|(first, others, _)| *first == name || others.contains(&name));
    found.map(|(name, _, permission)| (*name, *permission))
}

fn allowed(user: &User, name: &str) -> bool {
    find(name).is_some_and(|(name, permission)| {
        user.may(permission) || name == "near" && user.may("lookup")
    })
}

pub async fn register(context: &Context) {
    let names = ["co", "core", "coreprotect"].map(str::to_owned);
    let mut command = Command::new(&names, "CoreProtect").execute(Handler(""));
    let rest = || CommandNode::argument("arguments", &ArgumentType::String(StringType::Greedy));
    for (name, others, _) in COMMANDS {
        for name in std::iter::once(&name).chain(others) {
            let node = CommandNode::literal(name).require(Allowed(name)).execute(Handler(name));
            command = command.then(node.then(rest().execute(Handler(name))));
        }
    }
    command = command.then(rest().execute(Handler("")));
    context.register_command(command, format!("{NAMESPACE}co")).await;
}

async fn run(user: User, server: Server, name: &str, rest: &str) {
    if name.is_empty() {
        if rest.trim().is_empty() {
            return user.tell("Please use \"/co help\".");
        }
        let name = rest.split_whitespace().next().unwrap_or_default();
        return user.tell(&format!("Command \"{}\" not found.", clean(name)));
    }
    let Some((name, _)) = find(name) else { return };
    if !allowed(&user, name) {
        return user.tell("You do not have permission to do that.");
    }
    let words: Vec<&str> = rest.split_whitespace().collect();
    match name {
        "help" => help(&user, words.first().copied().unwrap_or_default()),
        "inspect" => inspect(&user, &words),
        "page" | "lookup" => {
            if let Some((page, rows)) = words.first().and_then(|w| params::page(w)).filter(|_| words.len() == 1) {
                return lookup::page(&user, page, rows);
            }
            if name == "page" || words.is_empty() {
                let usage = if name == "page" { "/co page <page>" } else { "/co lookup <params>" };
                return user.tell(&format!("Please use \"{usage}\"."));
            }
            if let Some(params) = read(&user, &words) {
                lookup::run(user, server, params).await;
            }
        }
        "near" => {
            if user.player.is_none() {
                return user.tell("Please run the command in-game.");
            }
            let near = Radius { x: 5, y: Some(5), z: 5 };
            lookup::run(user, server, Params { radius: Some(near), ..Params::default() }).await;
        }
        "rollback" | "restore" => {
            let restore = name == "restore";
            if words.is_empty() {
                return user.tell(&format!("Please use \"/co {} <params>\".", word(restore)));
            }
            if words[0].eq_ignore_ascii_case("cancel") {
                return rollback::cancel(&user);
            }
            if let Some(params) = read(&user, &words) {
                rollback::run(user, server, params, restore).await;
            }
        }
        "undo" => rollback::undo(user, server).await,
        "apply" => rollback::apply(user, server).await,
        "cancel" => rollback::cancel(&user),
        "teleport" => teleport(user, server, &words).await,
        "purge" => purge(user, server, &words).await,
        "reload" => {
            user.tell("Reloading configuration - please wait.");
            match crate::reload() {
                Ok(()) => user.tell("Configuration successfully reloaded."),
                Err(e) => user.tell(&format!("§c{e}")),
            }
        }
        "status" => status(&user),
        _ => consumer(&user, words.first().copied().unwrap_or_default()),
    }
}

fn read(user: &User, words: &[&str]) -> Option<Params> {
    let problem = match params::parse(words) {
        Ok(params) => return Some(params),
        Err(problem) => problem,
    };
    user.tell(&match problem {
        Problem::Parameter(word) => format!("\"{}\" is not a supported parameter.", clean(&word)),
        Problem::TimeRange => {
            "Invalid time range. Use an older value first, such as t:1d-1h.".to_owned()
        }
        Problem::Radius => "Please enter a valid radius.".to_owned(),
        Problem::Action => "That is not a valid action.".to_owned(),
        Problem::FilterLength => "Minimum message filter length is 3 characters.".to_owned(),
    });
    None
}

fn inspect(user: &User, words: &[&str]) {
    if user.player.is_none() {
        return user.tell("Please run the command in-game.");
    }
    let mut state = state();
    let on = state.inspecting.contains(&user.key);
    let wanted = match words.first().map(|word| word.to_lowercase()).as_deref() {
        Some("on") => true,
        Some("off") => false,
        _ => !on,
    };
    let what = if wanted { "enabled" } else { "disabled" };
    if wanted == on {
        return user.tell(&format!("Inspector already {what}."));
    }
    if wanted {
        state.inspecting.insert(user.key.clone());
    } else {
        state.inspecting.remove(&user.key);
    }
    user.tell(&format!("Inspector now {what}."));
}

async fn teleport(user: User, server: Server, words: &[&str]) {
    let Some(player) = &user.player else {
        return user.tell("Teleport command can only be used by players.");
    };
    let usage = "Please use \"/co teleport <world> <x> <y> <z>\".";
    let own = || player.get_world().get_dimension();
    let (name, rest) = match words {
        [name, rest @ ..] if rest.len() == 3 || name.parse::<f64>().is_err() => {
            ((*name).to_owned(), rest)
        }
        rest => (own(), rest),
    };
    let numbers: Option<Vec<f64>> = rest.iter().map(|word| word.parse().ok()).collect();
    let (x, y, z) = match numbers.as_deref() {
        Some(&[x, y, z]) if x.is_finite() && y.is_finite() && z.is_finite() => (x, y, z),
        Some(&[x, z]) if x.is_finite() && z.is_finite() => (x, player.get_position().1, z),
        _ => return user.tell(usage),
    };
    let found = world::worlds(&server).into_iter().find(|(world, _)| lookup::is_world(world, &name));
    let Some((dimension, world)) = found else {
        return user.tell(&format!("World \"{}\" not found.", clean(&name)));
    };
    // Up, out of blocks.
    let (bx, bz) = (x.floor() as i32, z.floor() as i32);
    if !world.is_chunk_loaded(bx >> 4, bz >> 4) {
        _ = world.load_chunk(bx >> 4, bz >> 4, true).await;
    }
    let solid = |y: i32| world.get_block_state(world::to_host([bx, y, bz])).is_solid;
    let start = (y.floor() as i32).clamp(world.get_min_y(), world.get_max_y());
    let mut up = start;
    while up < world.get_max_y() && (solid(up) || solid(up + 1)) {
        up += 1;
    }
    let y = if up == start { y } else { f64::from(up) };
    player.teleport((x, y, z), None, None, world).await;
    let plain = dimension.strip_prefix("minecraft:").unwrap_or(&dimension);
    user.tell(&format!("Teleported to x{bx}/y{up}/z{bz}/{plain}."));
}

async fn purge(user: User, server: Server, words: &[&str]) {
    if words.is_empty() {
        return user.tell("Please use \"/co purge t:<time>\".");
    }
    let Some(params) = read(&user, words) else { return };
    let kill_only = params.actions.is_empty() || params.actions == [Action::Kill];
    if !params.users.is_empty() || !params.filter.is_empty() || !kill_only {
        return user.tell("Please use \"/co help purge\".");
    }
    let (days, least) = if user.player.is_some() { ("30 days", 30 * 86_400) } else { ("24 hours", 86_400) };
    if params.time.start == 0 {
        return user.tell("Please use \"/co purge t:<time>\".");
    }
    let newest = if params.time.end > 0 { params.time.end } else { params.time.start };
    if newest < least {
        return user.tell(&format!("You can only purge data older than {days}."));
    }
    {
        let state = state();
        if state.purging {
            return user.tell("Purge in progress. Please try again later.");
        }
        if state.rolling {
            return user.tell("A rollback/restore is already in progress.");
        }
    }
    let mut filter = match filter(&user, &server, &params, params.radius) {
        Ok(filter) => filter,
        Err(problem) => return user.tell(&problem),
    };
    // Everything older than the time, not newer as in a lookup.
    filter.until = Some(now().saturating_sub(newest));
    filter.from = if params.time.end > 0 { filter.from } else { 0 };
    state().purging = true;
    let on = params.world.map_or_else(|| "#global".to_owned(), |world| format!("#{world}"));
    user.tell(&format!("Data purge started on \"{on}\"."));
    user.tell("Please note that this may take some time.");
    user.tell("Do not restart your server until completed.");
    catch_up(&server).await;
    let search = state().store.search(filter);
    hunt(server, search, move |_, found| async move {
        delete(user, found.iter().map(|found| found.id).collect(), 0);
    });
}

fn delete(user: User, mut ids: Vec<u64>, deleted: u64) {
    let part = ids.split_off(ids.len().saturating_sub(1000));
    let failed = state().store.delete(&part).err();
    let deleted = deleted + part.len() as u64;
    if let Some(e) = failed {
        tracing::error!("The log could not be purged: {e}");
        state().purging = false;
        return user.tell("Purge failed. Please try again later.");
    }
    if !ids.is_empty() {
        pumpkin_plugin_api::scheduler::schedule_delayed_task(1, move |_| async move {
            delete(user, ids, deleted);
        });
        return;
    }
    state().purging = false;
    user.tell("Data purge successful.");
    user.tell(&format!("{} of data deleted.", amount(deleted, "row", "rows")));
}

fn status(user: &User) {
    let state = state();
    user.send(text("§f----- §3CoreProtect§f -----"));
    user.send(text(&format!("§3Version: §fPumpkin CoreProtect v{}.", env!("CARGO_PKG_VERSION"))));
    user.send(text("§3Database: §fUsing redb."));
    let queued = state.store.queued() as u64;
    let items = plural(queued, "item", "items");
    user.send(text(&format!("§3Consumer: §f{} {items} in queue.", grouped(queued))));
}

fn consumer(user: &User, word: &str) {
    if user.player.is_some() {
        return user.tell("Please run the command from the console.");
    }
    let mut state = state();
    let pause = match word {
        "pause" | "disable" | "stop" => true,
        "resume" | "enable" | "start" => false,
        _ => return user.tell("Please use \"/co consumer <pause|resume>\"."),
    };
    let what = if pause { "paused" } else { "resumed" };
    if state.paused == pause {
        return user.tell(&format!("Consumer queue processing already {what}."));
    }
    state.paused = pause;
    user.tell(&format!("Consumer queue processing has been {what}."));
}

fn help(user: &User, topic: &str) {
    let line = |command: &str, about: &str| user.send(text(&format!("§3/co {command} §f- {about}")));
    let part = |param: &str, about: &str| user.send(text(&format!("§3| §7{param} §f- {about}")));
    let tip = |tip: &str| user.send(text(&format!("§7§o{tip}")));
    let params = |verb: &str, name: &str| {
        line(&format!("{name} §7<params>"), &format!("Perform the {verb}."));
        part("u:<users>", &format!("Specify the user(s) to {verb}."));
        part("t:<time>", &format!("Specify the amount of time to {verb}."));
        part("r:<radius>", &format!("Specify a radius area to limit the {verb} to."));
        part("c:<x,y,z>", "Set the center of a radius using coordinates.");
        part("a:<action>", &format!("Restrict the {verb} to a certain action."));
        part("i:<include>", &format!("Include specific blocks/entities in the {verb}."));
        part("e:<exclude>", &format!("Exclude blocks/users from the {verb}."));
        if verb == "lookup" {
            part("f:<filter>", "Filter chat, command, or sign text.");
        }
        tip("Please see \"/co help <param>\" for detailed parameter info.");
    };
    user.send(text("§f----- §3CoreProtect Help§f -----"));
    let word = topic.to_lowercase();
    match word.trim_end_matches(':') {
        "" => {
            line("help §7<command>", "Display more info for that command.");
            line("§7inspect", "Turns the block inspector on or off.");
            line("§7rollback §3<params>", "Rollback block data.");
            line("§7restore §3<params>", "Restore block data.");
            line("§7lookup §3<params>", "Advanced block data lookup.");
            line("§7purge §3<params>", "Delete old block data.");
            line("§7reload", "Reloads the configuration file.");
            line("§7status", "Displays the plugin status.");
        }
        "help" => line("help", "Displays a list of all commands."),
        "inspect" | "inspector" | "in" => {
            user.send(text("§3With the inspector enabled, you can do the following:"));
            for about in [
                "Left-click a block to see who placed that block.",
                "Right-click a block to see what adjacent block was broken.",
                "Place a block to see what block was broken at that location.",
                "Place a block in liquid (etc) to see who placed it.",
                "Right-click on a door, chest, etc, to see who last used it.",
            ] {
                user.send(text(&format!("* {about}")));
            }
            tip("Tip: You can use just \"/co i\" for quicker access.");
        }
        "params" | "param" | "parameters" | "parameter" => params("lookup", "lookup"),
        "rollback" | "rollbacks" | "rb" | "ro" => params("rollback", "rollback"),
        "restore" | "restores" | "re" | "rs" => params("restore", "restore"),
        "lookup" | "lookups" | "l" => {
            line("lookup <params>", "Advanced block data lookup.");
            line("l <params>", "Command shortcut.");
            line("lookup <page[:rows]>", "Use after inspecting a block to view logs.");
            tip("Please see \"/co help params\" for detailed parameter info.");
        }
        "page" | "pg" => line("page <page[:rows]>", "Use after inspecting a block to view logs."),
        "near" => line("near", "Look up nearby activity."),
        "undo" => line("undo", "Undo the last rollback/restore."),
        "purge" | "purges" => {
            line("purge §7<params>", "Delete data older than specified time.");
            part("t:<time>", "Specify the amount of time to purge.");
            part("r:<world/radius>", "Specify a world or radius to limit the purge to.");
            part("i:<include>", "Include specific blocks or entity kills in the purge.");
            part("e:<exclude>", "Keep entity kills of these types.");
            part("a:kill", "Only purge entity kills.");
            tip("For example, \"/co purge t:30d\" will delete all data older than one month, and only keep the last 30 days of data.");
        }
        "reload" => line("reload", "Reloads the configuration file."),
        "status" | "stats" | "version" => line("status", "View the plugin status and version information."),
        "consumer" => line("consumer §7<pause|resume>", "Pause or resume the database consumer."),
        "teleport" | "tp" => line("teleport <world> <x> <y> <z>", "Teleport to a location."),
        "c" | "coords" | "coordinates" => {
            line("lookup r:<radius> c:<x,y,z>", "Set the center of a radius using coordinates.");
        }
        "u" | "user" | "users" => {
            line("lookup u:<users>", "Specify the user(s) to lookup.");
            tip("Examples: [u:Notch], [u:Notch,#enderman]");
        }
        "t" | "time" => {
            line("lookup t:<time>", "Specify the amount of time to lookup.");
            tip("Examples: [t:2w5d7h2m10s], [t:5d2h], [t:2.50h]");
        }
        "r" | "radius" => {
            line("lookup r:<radius>", "Specify a radius area.");
            tip("Examples: [r:10] (Only make changes within 10 blocks of you)");
        }
        "a" | "action" | "actions" => {
            line("lookup a:<action>", "Restrict the lookup to a certain action.");
            tip("Examples: [a:block], [a:+block], [a:-block], [a:click], [a:container], [a:kill], [a:chat], [a:command], [a:sign], [a:session], [a:username]");
        }
        "f" | "filter" => {
            line("lookup a:<chat|command|sign> f:<filter>", "Filter chat, command, or sign text.");
            tip("Examples: [a:command f:/co], [a:sign f:-Shop]");
        }
        "i" | "include" | "b" | "block" | "blocks" => {
            line("lookup i:<include>", "Include specific blocks/entities.");
            tip("Examples: [i:stone], [i:zombie], [i:stone,oak_wood,bedrock]");
        }
        "e" | "exclude" => {
            line("lookup e:<exclude>", "Exclude blocks/users.");
            tip("Examples: [e:stone], [e:Notch], [e:stone,Notch]");
        }
        _ => user.send(text(&format!(
            "§fInformation for command \"/co help {}\" not found.",
            clean(topic)
        ))),
    }
}
