//! `config.yml`, with the names and defaults of CoreProtect's.

use std::{fs, io};

macro_rules! config {
    ($($(#[$comment:meta])* $name:ident $key:literal: $kind:ty = $default:literal, $about:literal;)*) => {
        #[derive(Clone, Debug, PartialEq)]
        pub struct Config {
            $($(#[$comment])* pub $name: $kind,)*
        }
        impl Default for Config {
            fn default() -> Self {
                Self { $($name: $default,)* }
            }
        }
        impl Config {
            fn parse(text: &str) -> Self {
                let mut config = Self::default();
                for line in text.lines() {
                    let line = line.split('#').next().unwrap_or("");
                    let Some((key, value)) = line.split_once(':') else { continue };
                    let value = value.trim().trim_matches(['"', '\'']);
                    match key.trim() {
                        $($key => config.$name = value.parse().unwrap_or($default),)*
                        _ => {}
                    }
                }
                config
            }
            fn print(&self) -> String {
                let mut text = String::from("# CoreProtect Config\n");
                $(text += &format!("\n# {}\n{}: {}\n", $about, $key, self.$name);)*
                text
            }
        }
    };
}

config! {
    verbose "verbose": bool = true, "If enabled, extra data is displayed during rollbacks and restores.";
    default_radius "default-radius": i32 = 10, "If no radius is specified in a rollback or restore, this value will be used. Set to \"0\" to disable automatically adding a radius.";
    max_radius "max-radius": i32 = 100, "The maximum radius that can be used in a command. Set to \"0\" to disable. To run a rollback or restore without a radius, you can use \"r:#global\".";
    rollback_items "rollback-items": bool = true, "If enabled, items taken from containers (etc) will be included in rollbacks.";
    rollback_entities "rollback-entities": bool = true, "If enabled, entities, such as killed animals, will be included in rollbacks.";
    block_place "block-place": bool = true, "Logs blocks placed by players.";
    block_break "block-break": bool = true, "Logs blocks broken by players.";
    natural_break "natural-break": bool = true, "Logs blocks that break off of other blocks; for example, a sign or torch falling off of a dirt block that a player breaks. This is required for beds/doors to properly rollback.";
    block_movement "block-movement": bool = true, "Properly track block movement, such as sand or gravel falling.";
    pistons "pistons": bool = true, "Properly track blocks moved by pistons.";
    dispensers "dispensers": bool = true, "Logs blocks changed by dispensers.";
    block_burn "block-burn": bool = true, "Logs blocks that burn up in a fire.";
    block_ignite "block-ignite": bool = true, "Logs when a block naturally ignites, such as from fire spreading.";
    explosions "explosions": bool = true, "Logs explosions, such as TNT and Creepers.";
    entity_change "entity-change": bool = true, "Track when an entity changes a block, such as an Enderman destroying blocks. Applied when the server starts.";
    entity_kills "entity-kills": bool = true, "Logs killed entities, such as killed cows and enderman.";
    sign_text "sign-text": bool = true, "Logs text on signs. If disabled, signs will be blank when rolled back.";
    buckets "buckets": bool = true, "Logs lava and water sources placed/removed by players who are using buckets.";
    leaf_decay "leaf-decay": bool = true, "Logs natural tree leaf decay.";
    tree_growth "tree-growth": bool = true, "Logs tree growth. Trees are linked to the player who planted the sapling.";
    mushroom_growth "mushroom-growth": bool = true, "Logs mushroom growth.";
    portals "portals": bool = true, "Logs when portals such as Nether portals generate naturally.";
    water_flow "water-flow": bool = true, "Logs water flow. If water destroys other blocks, such as torches, this allows it to be properly rolled back.";
    lava_flow "lava-flow": bool = true, "Logs lava flow. If lava destroys other blocks, such as torches, this allows it to be properly rolled back.";
    liquid_tracking "liquid-tracking": bool = true, "Allows liquid to be properly tracked and linked to players. For example, if a player places water which flows and destroys torches, it can all be properly restored by rolling back that single player.";
    item_transactions "item-transactions": bool = true, "Track item transactions, such as when a player takes items from a chest, furnace, or dispenser.";
    hopper_transactions "hopper-transactions": bool = true, "Track all hopper transactions, such as when a hopper removes items from a chest, furnace, or dispenser.";
    player_interactions "player-interactions": bool = true, "Track player interactions, such as when a player opens a door, presses a button, or opens a chest. Player interactions can't be rolled back.";
    player_messages "player-messages": bool = true, "Logs messages that players send in the chat.";
    player_commands "player-commands": bool = true, "Logs all commands used by players.";
    player_sessions "player-sessions": bool = true, "Logs the logins and logouts of players.";
    username_changes "username-changes": bool = true, "Logs when a player changes their Minecraft username.";
}

impl Config {
    /// Reads the file and writes it again, so that it has every option.
    pub fn load(file: &str) -> io::Result<Self> {
        let config = match fs::read_to_string(file) {
            Ok(text) => Self::parse(&text),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e),
        };
        fs::write(file, config.print())?;
        Ok(config)
    }
}

/// `blacklist.txt`: users, commands and blocks that aren't logged, one on each line.
#[derive(Default)]
pub struct Blacklist(Vec<String>);

impl Blacklist {
    pub fn load(file: &str) -> Self {
        let text = fs::read_to_string(file).unwrap_or_default();
        Self(text.lines().map(|l| l.trim().to_lowercase()).filter(|l| !l.is_empty()).collect())
    }
    pub fn has(&self, user: &str, what: &str) -> bool {
        if self.0.is_empty() {
            return false;
        }
        let (user, what) = (user.to_lowercase(), what.to_lowercase());
        let both = format!("{what}@{user}");
        self.0.iter().any(|line| *line == user || *line == what || *line == both)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_survive_printing() {
        let config = Config::parse("max-radius: 50 # small\nwater-flow: false\npistons: maybe\nx: y");
        let expected = Config { max_radius: 50, water_flow: false, ..Config::default() };
        assert_eq!(config, expected);
        assert_eq!(Config::parse(&config.print()), expected);
    }

    #[test]
    fn blacklist() {
        let list = Blacklist(vec!["#creeper".into(), "/help".into(), "minecraft:stone@ann".into()]);
        assert!(list.has("#creeper", "x") && list.has("Bob", "/help"));
        assert!(list.has("Ann", "minecraft:stone") && !list.has("Bob", "minecraft:stone"));
    }
}
