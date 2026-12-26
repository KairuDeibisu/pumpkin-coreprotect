//! CoreProtect (https://github.com/PlayPro/CoreProtect) for Pumpkin: logs what happens and rolls
//! it back.

mod command;
mod config;
mod entities;
mod lookup;
mod nbt;
mod params;
mod record;
mod rollback;
mod store;
mod text;
mod watch;
mod world;

use std::{
    collections::{HashMap, HashSet},
    fs,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use config::{Blacklist, Config};
use lookup::Results;
use pumpkin_plugin_api::{
    Context, Plugin, PluginMetadata,
    permission::{Permission, PermissionDefault, PermissionLevel},
    scheduler::schedule_repeating_task,
};
use record::{Note, Place, Traces};
use rollback::{Last, Preview};
use store::Store;
use tracing::error;
use watch::Watches;
use world::Block;

struct State {
    folder: String,
    config: Config,
    blacklist: Blacklist,
    store: Store,
    blocks: HashMap<u16, Arc<Block>>,
    traces: Traces,
    /// Changes of which the outcome is known, but that aren't logged yet.
    done: Vec<(Place, Note, Arc<Block>)>,
    /// The bed or anchor that was last clicked.
    explosive: Option<(Place, String)>,
    watches: Watches,
    /// Players with the inspector, by UUID. The console has no UUID below.
    inspecting: HashSet<String>,
    results: HashMap<String, Results>,
    rollbacks: HashMap<String, Last>,
    previews: HashMap<String, Preview>,
    /// Mobs that a rollback brought back, by the row about their death.
    spawned: HashMap<u64, (u64, u64)>,
    rolling: bool,
    purging: bool,
    paused: bool,
    seconds: u64,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

struct Guard(MutexGuard<'static, Option<State>>);
impl std::ops::Deref for Guard {
    type Target = State;
    fn deref(&self) -> &State {
        self.0.as_ref().expect("events come after loading")
    }
}
impl std::ops::DerefMut for Guard {
    fn deref_mut(&mut self) -> &mut State {
        self.0.as_mut().expect("events come after loading")
    }
}

/// Never keep it across an await, or while asking for it again.
fn state() -> Guard {
    Guard(STATE.lock().unwrap_or_else(PoisonError::into_inner))
}

impl State {
    fn leave(&mut self, player: &str) {
        self.inspecting.remove(player);
        self.results.remove(player);
        self.previews.remove(player);
    }

    /// Every second.
    fn tick(&mut self) {
        self.seconds += 1;
        if self.seconds.is_multiple_of(10) {
            self.log_hoppers();
        }
        if !self.paused {
            self.write(self.seconds.is_multiple_of(30));
        }
    }

    fn write(&mut self, durable: bool) {
        if let Err(e) = self.store.write(durable) {
            error!("The log could not be written: {e}");
        }
    }
}

/// Reads the settings again.
fn reload() -> Result<(), String> {
    let mut state = state();
    state.config = Config::load(&format!("{}/config.yml", state.folder))
        .map_err(|e| format!("Could not read config.yml: {e}"))?;
    state.blacklist = Blacklist::load(&format!("{}/blacklist.txt", state.folder));
    Ok(())
}

struct CoreProtect;
impl Plugin for CoreProtect {
    fn new() -> Self {
        Self
    }
    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: "pumpkin-coreprotect".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            authors: vec!["Toolbelts".into()],
            description: "CoreProtect's block logging and rollbacks for Pumpkin".into(),
            dependencies: vec![],
            permissions: vec!["fs.read.data".into(), "fs.write.data".into()],
        }
    }
    async fn on_load(&self, context: Context) -> pumpkin_plugin_api::Result<()> {
        let folder = context.get_data_folder();
        fs::create_dir_all(&folder).map_err(|e| format!("Could not create {folder}: {e}"))?;
        let config = Config::load(&format!("{folder}/config.yml"))
            .map_err(|e| format!("Could not read config.yml: {e}"))?;
        let store = Store::open(format!("{folder}/database.redb"))
            .map_err(|e| format!("Could not open the database: {e}"))?;
        *STATE.lock().unwrap_or_else(PoisonError::into_inner) = Some(State {
            config,
            blacklist: Blacklist::load(&format!("{folder}/blacklist.txt")),
            store,
            folder,
            blocks: HashMap::new(),
            traces: Traces::default(),
            done: Vec::new(),
            explosive: None,
            watches: Watches::default(),
            inspecting: HashSet::new(),
            results: HashMap::new(),
            rollbacks: HashMap::new(),
            previews: HashMap::new(),
            spawned: HashMap::new(),
            rolling: false,
            purging: false,
            paused: false,
            seconds: 0,
        });
        let register = |node: &str, description: &str, default| {
            context.register_permission(&Permission {
                node: format!("{}{node}", text::NAMESPACE),
                description: description.into(),
                default,
                children: vec![],
            })
        };
        // As in CoreProtect everyone has the command, and each part of it its own permission.
        register("co", "Use /co", PermissionDefault::Allow)?;
        for node in [
            "help", "inspect", "lookup", "lookup.near", "rollback", "restore", "teleport", "purge",
            "reload", "status", "consumer",
        ] {
            let about = format!("Use /co {node}");
            register(node, &about, PermissionDefault::Op(PermissionLevel::Two))?;
        }
        command::register(&context).await;
        lookup::register(&context);
        record::register(&context);
        watch::register(&context);
        schedule_repeating_task(20, 20, |_| async { state().tick() });
        Ok(())
    }
    async fn on_unload(&self, _context: Context) -> pumpkin_plugin_api::Result<()> {
        if let Some(state) = STATE.lock().unwrap_or_else(PoisonError::into_inner).as_mut() {
            state.log_hoppers();
            state.write(true);
        }
        Ok(())
    }
}

pumpkin_plugin_api::register_plugin!(CoreProtect);
