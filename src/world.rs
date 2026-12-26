//! Blocks, their states and what is in containers.

use std::collections::HashMap;

use pumpkin_plugin_api::{
    Inventory, ItemStack, Server, World,
    common::BlockPos,
    host::{
        block_entity::BlockEntityType,
        world::{block_state_to_info, resolve_block_state},
    },
};

pub type Pos = [i32; 3];

pub fn to_host([x, y, z]: Pos) -> BlockPos {
    BlockPos { x, y, z }
}
pub fn from_host(pos: BlockPos) -> Pos {
    [pos.x, pos.y, pos.z]
}
pub const fn add([x, y, z]: Pos, [a, b, c]: Pos) -> Pos {
    [x + a, y.saturating_add(b), z + c]
}

/// North, east, south, west, down and up.
pub const SIDES: [Pos; 6] = [[0, 0, -1], [1, 0, 0], [0, 0, 1], [-1, 0, 0], [0, -1, 0], [0, 1, 0]];

/// By its name in block states, or as the server or the plugin API print a direction.
pub fn direction(name: &str) -> Option<Pos> {
    let name = name.rsplit("::").next().unwrap_or(name);
    let names = ["north", "east", "south", "west", "down", "up"];
    names.iter().position(|known| known.eq_ignore_ascii_case(name)).map(|side| SIDES[side])
}

pub fn worlds(server: &Server) -> HashMap<String, World> {
    server.get_all_worlds().into_iter().map(|world| (world.get_dimension(), world)).collect()
}

pub fn is_loaded(world: &World, pos: Pos) -> bool {
    world.is_chunk_loaded(pos[0] >> 4, pos[2] >> 4)
}

/// A state of a block, by what doesn't change between versions of the server.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Block {
    /// With `minecraft:`.
    pub name: String,
    /// Sorted, like `facing=north,half=top`.
    pub state: String,
}

impl Block {
    pub fn of(id: u16) -> Self {
        let Some(info) = block_state_to_info(id) else { return Self::default() };
        let mut properties: Vec<_> =
            info.properties.iter().map(|(key, value)| format!("{key}={value}")).collect();
        properties.sort();
        let name = if info.name.contains(':') { info.name } else { format!("minecraft:{}", info.name) };
        Self { name, state: properties.join(",") }
    }
    pub fn at(world: &World, pos: Pos) -> Self {
        Self::of(world.get_block_state_id(to_host(pos)))
    }
    pub fn id(&self) -> Option<u16> {
        let properties: Vec<(String, String)> = self
            .state
            .split(',')
            .filter_map(|property| property.split_once('='))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect();
        // A property may be gone in a newer version.
        resolve_block_state(&self.name, &properties)
            .or_else(|| resolve_block_state(&self.name, &[]))
    }
    pub fn property(&self, name: &str) -> &str {
        let mut properties = self.state.split(',').filter_map(|property| property.split_once('='));
        properties.find(|(key, _)| *key == name).map_or("", |(_, value)| value)
    }
    pub fn plain(&self) -> &str {
        self.name.strip_prefix("minecraft:").unwrap_or(&self.name)
    }
    pub fn is_air(&self) -> bool {
        matches!(self.plain(), "" | "air" | "cave_air" | "void_air")
    }
    pub fn is_liquid(&self) -> bool {
        matches!(self.plain(), "water" | "lava" | "bubble_column")
    }
    /// Water or lava, also inside of another block.
    pub fn liquid(&self) -> Option<&'static str> {
        match self.plain() {
            "lava" => Some("lava"),
            "water" | "bubble_column" | "kelp" | "kelp_plant" | "seagrass" | "tall_seagrass" => {
                Some("water")
            }
            _ => (self.property("waterlogged") == "true").then_some("water"),
        }
    }
    pub fn is_fire(&self) -> bool {
        matches!(self.plain(), "fire" | "soul_fire")
    }
    pub fn is_container(&self) -> bool {
        let name = self.plain();
        const ENDS: [&str; 10] = [
            "chest", "barrel", "shulker_box", "hopper", "dispenser", "dropper", "furnace", "smoker",
            "brewing_stand", "crafter",
        ];
        name != "ender_chest" && ENDS.iter().any(|end| name.ends_with(end))
    }
    /// Whether its contents change without a player.
    pub fn is_working(&self) -> bool {
        let name = self.plain();
        ["furnace", "smoker", "brewing_stand", "crafter"].iter().any(|end| name.ends_with(end))
    }
    /// Whether it can have more than its state, such as text or a pattern.
    pub fn has_entity(&self) -> bool {
        const PARTS: [&str; 24] = [
            "sign", "banner", "_head", "_skull", "lectern", "campfire", "bee", "jukebox", "spawner",
            "beacon", "command_block", "decorated_pot", "bookshelf", "_shelf", "conduit", "vault",
            "comparator", "sculk", "enchanting_table", "suspicious_", "structure_block", "jigsaw",
            "creaking_heart", "golem_statue",
        ];
        self.is_container() || PARTS.iter().any(|part| self.plain().contains(part))
    }
    pub fn falls(&self) -> bool {
        let name = self.plain();
        matches!(
            name,
            "sand" | "red_sand" | "gravel" | "dragon_egg" | "pointed_dripstone" | "scaffolding"
                | "suspicious_sand" | "suspicious_gravel"
        ) || name.ends_with("anvil")
            || name.ends_with("concrete_powder")
    }
    /// CoreProtect's `INTERACT_BLOCKS`: using them doesn't build.
    pub fn is_used(&self) -> bool {
        let name = self.plain();
        const ENDS: [&str; 6] = ["_fence_gate", "_trapdoor", "_door", "_button", "anvil", "chest"];
        self.is_container()
            || matches!(
                name,
                "note_block" | "lever" | "repeater" | "comparator" | "grindstone" | "loom"
                    | "crafting_table" | "cartography_table" | "enchanting_table" | "smithing_table"
                    | "stonecutter" | "respawn_anchor"
            )
            || name != "iron_door" && name != "iron_trapdoor" && ENDS.iter().any(|end| name.ends_with(end))
    }
}

/// The blocks of the container at `pos`: two for a double chest, none if it isn't a container.
pub fn container(world: &World, pos: Pos) -> Vec<Pos> {
    let this = Block::at(world, pos);
    if !this.is_container() {
        return Vec::new();
    }
    let turn = match this.property("type") {
        "left" => 1,
        "right" => 3,
        _ => return vec![pos],
    };
    let facing = this.property("facing");
    let names = ["north", "east", "south", "west"];
    if let Some(index) = names.iter().position(|name| *name == facing) {
        let other = add(pos, SIDES[(index + turn) % 4]);
        let seen = Block::at(world, other);
        let opposite = if turn == 1 { "right" } else { "left" };
        if seen.name == this.name
            && seen.property("facing") == facing
            && seen.property("type") == opposite
        {
            // The same first half, whichever was asked for.
            return if pos < other { vec![pos, other] } else { vec![other, pos] };
        }
    }
    vec![pos]
}

pub fn inventory(world: &World, pos: Pos) -> Option<Inventory> {
    use BlockEntityType as T;
    let container = match world.get_block_entity(to_host(pos))? {
        T::ChestBlockEntity(b) => b.get_container(),
        T::TrappedChestBlockEntity(b) => b.get_container(),
        T::BarrelBlockEntity(b) => b.get_container(),
        T::ShulkerBoxBlockEntity(b) => b.get_container(),
        T::HopperBlockEntity(b) => b.get_container(),
        T::DispenserBlockEntity(b) => b.get_container(),
        T::DropperBlockEntity(b) => b.get_container(),
        T::FurnaceBlockEntity(b) => b.get_container(),
        T::SmokerBlockEntity(b) => b.get_container(),
        T::BlastingFurnaceBlockEntity(b) => b.get_container(),
        T::BrewingStandBlockEntity(b) => b.get_container(),
        T::CrafterBlockEntity(b) => b.get_container(),
        T::ContainerBlockEntity(b) => b,
        _ => return None,
    };
    Some(container.get_inventory())
}

pub fn contents(world: &World, halves: &[Pos]) -> Option<Vec<ItemStack>> {
    let inventories: Option<Vec<_>> = halves.iter().map(|half| inventory(world, *half)).collect();
    Some(inventories?.iter().flat_map(|i| i.get_all_items().into_iter().flatten()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directions() {
        for name in ["up", "Up", "BlockDirection::Up"] {
            assert_eq!(direction(name), Some([0, 1, 0]));
        }
        assert_eq!(direction("BlockDirection::North"), Some([0, 0, -1]));
        assert_eq!(direction("x"), None);
    }

    #[test]
    fn blocks_by_what_they_do() {
        let block = |name: &str| Block { name: format!("minecraft:{name}"), state: "waterlogged=true".into() };
        for name in ["chest", "waxed_copper_chest", "barrel", "red_shulker_box", "blast_furnace"] {
            assert!(block(name).is_container() && block(name).is_used(), "{name}");
        }
        for name in ["ender_chest", "oak_door", "stone_button", "lever", "damaged_anvil"] {
            assert!(!block(name).is_container() && block(name).is_used(), "{name}");
        }
        assert!(!block("iron_door").is_used() && !block("stone").is_used());
        assert_eq!((block("lava").liquid(), block("oak_stairs").liquid()), (Some("lava"), Some("water")));
        assert!(block("oak_wall_sign").has_entity() && !block("stone").has_entity());
    }
}
