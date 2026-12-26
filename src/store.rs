//! The log, in a redb database. Names of blocks, items and entities are stored once and rows refer
//! to them by number, as in CoreProtect's tables.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

use redb::{Database, Durability, ReadableDatabase, ReadableTable, TableDefinition};

const ROWS: TableDefinition<u64, &[u8]> = TableDefinition::new("rows");
/// World, chunk x, chunk z and row, with where in the chunk and the action, so that most rows of
/// a chunk needn't be read.
const PLACES: TableDefinition<(u32, i32, i32, u64), u64> = TableDefinition::new("places");
const BY_USER: TableDefinition<(u32, u64), ()> = TableDefinition::new("by_user");
const WORDS: TableDefinition<u32, &str> = TableDefinition::new("words");
/// Name and UUID. Users that aren't players, such as `#tnt`, have no UUID.
const USERS: TableDefinition<u32, (&str, &str)> = TableDefinition::new("users");

/// What happened. The first five are numbered as in CoreProtect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Action {
    Break = 0,
    Place = 1,
    Click = 2,
    Kill = 3,
    Remove = 5,
    Add = 6,
    Chat = 7,
    Command = 8,
    Login = 9,
    Logout = 10,
    Username = 11,
    Sign = 12,
}

impl Action {
    fn from(number: u8) -> Option<Self> {
        use Action::*;
        [Break, Place, Click, Kill, Remove, Add, Chat, Command, Login, Logout, Username, Sign]
            .into_iter()
            .find(|action| *action as u8 == number)
    }
    /// Whether a rollback can undo it.
    pub const fn reversible(self) -> bool {
        matches!(
            self,
            Self::Break | Self::Place | Self::Kill | Self::Remove | Self::Add | Self::Sign
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// Seconds since 1970.
    pub time: u64,
    pub user: u32,
    pub action: Action,
    pub world: u32,
    pub x: i32,
    pub y: i32,
    pub z: i32,
    /// The block, item or entity by its id.
    pub kind: u32,
    /// The block with its properties.
    pub state: u32,
    pub amount: u32,
    /// The block entity, the item, or the text of a message.
    pub meta: Vec<u8>,
    pub rolled_back: bool,
}

impl Row {
    fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(42 + self.meta.len());
        bytes.extend(self.time.to_le_bytes());
        for number in [self.user, self.world, self.x as u32, self.y as u32, self.z as u32] {
            bytes.extend(number.to_le_bytes());
        }
        for number in [self.kind, self.state, self.amount] {
            bytes.extend(number.to_le_bytes());
        }
        bytes.extend([self.action as u8, u8::from(self.rolled_back)]);
        bytes.extend(&self.meta);
        bytes
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let number = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
        Some(Self {
            time: u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?),
            user: number(8)?,
            world: number(12)?,
            x: number(16)? as i32,
            y: number(20)? as i32,
            z: number(24)? as i32,
            kind: number(28)?,
            state: number(32)?,
            amount: number(36)?,
            action: Action::from(*bytes.get(40)?)?,
            rolled_back: *bytes.get(41)? != 0,
            meta: bytes.get(42..)?.to_vec(),
        })
    }

    fn place(&self) -> u64 {
        let within = (self.x & 15) as u64 | ((self.z & 15) as u64) << 4;
        within | (self.action as u64) << 8 | u64::from(self.y as u32) << 32
    }
}

/// An area including both corners.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub min: [i32; 3],
    pub max: [i32; 3],
}

impl Area {
    pub fn has(&self, [x, y, z]: [i32; 3]) -> bool {
        let within = |n: i32, axis: usize| (self.min[axis]..=self.max[axis]).contains(&n);
        within(x, 0) && within(y, 1) && within(z, 2)
    }
    fn chunks(&self) -> i64 {
        let side = |axis: usize| i64::from(self.max[axis] >> 4) - i64::from(self.min[axis] >> 4) + 1;
        side(0) * side(2)
    }
}

/// Empty lists mean anything.
#[derive(Clone, Debug, Default)]
pub struct Filter {
    pub users: HashSet<u32>,
    pub not_users: HashSet<u32>,
    pub actions: Vec<Action>,
    pub world: Option<u32>,
    pub area: Option<Area>,
    pub from: u64,
    pub until: Option<u64>,
    pub kinds: HashSet<u32>,
    pub not_kinds: HashSet<u32>,
    pub rolled_back: Option<bool>,
}

impl Filter {
    fn has(&self, row: &Row) -> bool {
        (self.actions.is_empty() || self.actions.contains(&row.action))
            && row.time >= self.from
            && self.until.is_none_or(|until| row.time <= until)
            && (self.users.is_empty() || self.users.contains(&row.user))
            && !self.not_users.contains(&row.user)
            && self.world.is_none_or(|world| world == row.world)
            && self.area.is_none_or(|area| area.has([row.x, row.y, row.z]))
            && (self.kinds.is_empty() || self.kinds.contains(&row.kind))
            && !self.not_kinds.contains(&row.kind)
            && self.rolled_back.is_none_or(|rolled_back| rolled_back == row.rolled_back)
    }
}

/// A search that can be done bit by bit, newest rows first.
pub struct Search {
    filter: Filter,
    /// Where to go on in each part of the index that still has to be searched.
    parts: Vec<Part>,
    pub found: Vec<Found>,
}

/// Rows aren't kept while searching, a plugin has little memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    pub id: u64,
    pub world: u32,
    pub chunk: (i32, i32),
}

enum Part {
    Chunk(i32, i32, u64),
    User(u32, u64),
    All(u64),
}

/// Seconds since 1970.
pub fn now() -> u64 {
    std::time::UNIX_EPOCH.elapsed().map_or(0, |time| time.as_secs())
}

type Result<T> = std::result::Result<T, redb::Error>;

pub struct Store {
    db: Database,
    next: u64,
    last_time: u64,
    words: HashMap<String, u32>,
    word_list: Vec<String>,
    users: HashMap<String, u32>,
    user_list: Vec<(String, String)>,
    /// Not written yet.
    queue: Vec<Row>,
    new_words: usize,
    changed_users: HashSet<u32>,
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        // The default cache is 1 GiB, but plugins may only use 64 MiB.
        let db = Database::builder().set_cache_size(12 << 20).create(path)?;
        let write = db.begin_write()?;
        let (mut next, mut last_time) = (1, 0);
        let mut store_words = Vec::new();
        let mut store_users = Vec::new();
        {
            let rows = write.open_table(ROWS)?;
            if let Some((id, row)) = rows.last()? {
                next = id.value() + 1;
                last_time = Row::decode(row.value()).map_or(0, |row| row.time);
            }
            write.open_table(PLACES)?;
            write.open_table(BY_USER)?;
            for word in write.open_table(WORDS)?.iter()? {
                store_words.push(word?.1.value().to_owned());
            }
            for user in write.open_table(USERS)?.iter()? {
                let user = user?.1;
                let (name, uuid) = user.value();
                store_users.push((name.to_owned(), uuid.to_owned()));
            }
        }
        write.commit()?;
        let number = |(n, word): (usize, &String)| (word.clone(), n as u32);
        let words = store_words.iter().enumerate().map(number).collect();
        let names = store_users.iter().enumerate();
        let users = names.map(|(n, (name, _))| (name.to_lowercase(), n as u32)).collect();
        Ok(Self {
            db,
            next,
            last_time,
            words,
            new_words: store_words.len(),
            word_list: store_words,
            users,
            user_list: store_users,
            queue: Vec::new(),
            changed_users: HashSet::new(),
        })
    }

    /// The number of a block, item, entity or world.
    pub fn word(&mut self, word: &str) -> u32 {
        if let Some(number) = self.words.get(word) {
            return *number;
        }
        let number = self.word_list.len() as u32;
        self.word_list.push(word.to_owned());
        self.words.insert(word.to_owned(), number);
        number
    }
    pub fn known_word(&self, word: &str) -> Option<u32> {
        self.words.get(word).copied()
    }
    pub fn text(&self, number: u32) -> &str {
        self.word_list.get(number as usize).map_or("", String::as_str)
    }

    /// The number of someone or something that isn't identified by a UUID.
    pub fn user(&mut self, name: &str) -> u32 {
        self.find_user(name).unwrap_or_else(|| self.add_user(name, ""))
    }
    /// The number of a player, and whether they had another name before.
    pub fn player(&mut self, name: &str, uuid: &str) -> (u32, bool) {
        if let Some(number) = self.find_user(name)
            && self.user_list[number as usize].1 == uuid
        {
            return (number, false);
        }
        let Some(number) = self.user_list.iter().position(|(_, other)| other == uuid) else {
            return (self.add_user(name, uuid), false);
        };
        let old = std::mem::replace(&mut self.user_list[number].0, name.to_owned());
        let number = number as u32;
        if self.users.get(&old.to_lowercase()) == Some(&number) {
            self.users.remove(&old.to_lowercase());
        }
        self.users.insert(name.to_lowercase(), number);
        self.changed_users.insert(number);
        (number, true)
    }
    fn add_user(&mut self, name: &str, uuid: &str) -> u32 {
        let number = self.user_list.len() as u32;
        self.user_list.push((name.to_owned(), uuid.to_owned()));
        self.users.insert(name.to_lowercase(), number);
        self.changed_users.insert(number);
        number
    }
    /// Who placed what is there, among the latest changes of the chunk.
    pub fn placer(&self, world: u32, [x, y, z]: [i32; 3]) -> Option<u32> {
        let pos = |row: &&Row| (row.world, [row.x, row.y, row.z]) == (world, [x, y, z]);
        if let Some(row) = self.queue.iter().rev().find(pos) {
            return (row.action == Action::Place).then_some(row.user);
        }
        let area = Some(Area { min: [x, y, z], max: [x, y, z] });
        let actions = vec![Action::Break, Action::Place];
        let mut search =
            self.search(Filter { world: Some(world), area, actions, ..Filter::default() });
        self.advance(&mut search, 20_000).ok()?;
        let newest = search.found.iter().map(|found| found.id).max()?;
        let row = self.rows(&[newest]).ok()?.pop()?.1;
        (row.action == Action::Place).then_some(row.user)
    }
    pub fn find_user(&self, name: &str) -> Option<u32> {
        self.users.get(&name.to_lowercase()).copied()
    }
    pub fn user_name(&self, number: u32) -> &str {
        self.user_list.get(number as usize).map_or("", |(name, _)| name)
    }

    /// Queues a row. Times never go back, so that rows are in order of time.
    pub fn add(&mut self, mut row: Row) {
        row.time = row.time.max(self.last_time);
        self.last_time = row.time;
        self.queue.push(row);
    }
    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// Writes what is queued. Only a `durable` write reaches the disk, together with all before it.
    pub fn write(&mut self, durable: bool) -> Result<()> {
        let nothing = self.queue.is_empty()
            && self.changed_users.is_empty()
            && self.new_words == self.word_list.len();
        if nothing && !durable {
            return Ok(());
        }
        let mut write = self.db.begin_write()?;
        write
            .set_durability(if durable { Durability::Immediate } else { Durability::None })
            .map_err(redb::Error::from)?;
        {
            let mut words = write.open_table(WORDS)?;
            for (number, word) in self.word_list.iter().enumerate().skip(self.new_words) {
                words.insert(number as u32, word.as_str())?;
            }
            let mut users = write.open_table(USERS)?;
            for number in &self.changed_users {
                let (name, uuid) = &self.user_list[*number as usize];
                users.insert(number, (name.as_str(), uuid.as_str()))?;
            }
            let mut rows = write.open_table(ROWS)?;
            let mut places = write.open_table(PLACES)?;
            let mut by_user = write.open_table(BY_USER)?;
            for (id, row) in (self.next..).zip(&self.queue) {
                rows.insert(id, row.encode().as_slice())?;
                places.insert((row.world, row.x >> 4, row.z >> 4, id), row.place())?;
                by_user.insert((row.user, id), ())?;
            }
        }
        write.commit()?;
        self.next += self.queue.len() as u64;
        self.queue.clear();
        self.changed_users.clear();
        self.new_words = self.word_list.len();
        Ok(())
    }

    pub fn search(&self, filter: Filter) -> Search {
        let mut parts = Vec::new();
        match filter.area {
            // Beyond this many chunks reading everything is quicker.
            Some(area) if area.chunks() <= 4096 && filter.world.is_some() => {
                for x in area.min[0] >> 4..=area.max[0] >> 4 {
                    for z in area.min[2] >> 4..=area.max[2] >> 4 {
                        parts.push(Part::Chunk(x, z, u64::MAX));
                    }
                }
            }
            _ if !filter.users.is_empty() => {
                parts.extend(filter.users.iter().map(|user| Part::User(*user, u64::MAX)));
            }
            _ => parts.push(Part::All(u64::MAX)),
        }
        Search { filter, parts, found: Vec::new() }
    }

    /// Looks at up to `budget` more rows. True once everything was searched; then the rows are
    /// in order.
    pub fn advance(&self, search: &mut Search, budget: usize) -> Result<bool> {
        let read = self.db.begin_read()?;
        let rows = read.open_table(ROWS)?;
        let mut left = budget;
        let Search { filter, parts, found } = search;
        while let Some(part) = parts.last_mut() {
            let mut finished = true;
            // Rows are in order of time, so older ones needn't be looked at.
            let mut check = |id: u64| -> Result<bool> {
                let Some(bytes) = rows.get(id)? else { return Ok(true) };
                let Some(row) = Row::decode(bytes.value()) else { return Ok(true) };
                if filter.has(&row) {
                    found.push(Found { id, world: row.world, chunk: (row.x >> 4, row.z >> 4) });
                }
                Ok(row.time >= filter.from)
            };
            match part {
                Part::Chunk(x, z, before) => {
                    let places = read.open_table(PLACES)?;
                    let (world, area) = (filter.world.unwrap_or_default(), filter.area);
                    let key = |id| (world, *x, *z, id);
                    for entry in places.range(key(0)..key(*before))?.rev() {
                        let (key, place) = entry?;
                        let (id, place) = (key.value().3, place.value());
                        let pos = [
                            (*x << 4) + (place & 15) as i32,
                            (place >> 32) as u32 as i32,
                            (*z << 4) + (place >> 4 & 15) as i32,
                        ];
                        let action = Action::from((place >> 8) as u8);
                        let wanted = area.is_none_or(|area| area.has(pos))
                            && (filter.actions.is_empty()
                                || action.is_some_and(|action| filter.actions.contains(&action)));
                        *before = id;
                        left -= 1;
                        if wanted && !check(id)? {
                            break;
                        }
                        if left == 0 {
                            finished = false;
                            break;
                        }
                    }
                }
                Part::User(user, before) => {
                    let by_user = read.open_table(BY_USER)?;
                    for entry in by_user.range((*user, 0)..(*user, *before))?.rev() {
                        let id = entry?.0.value().1;
                        *before = id;
                        left -= 1;
                        if !check(id)? {
                            break;
                        }
                        if left == 0 {
                            finished = false;
                            break;
                        }
                    }
                }
                Part::All(before) => {
                    for entry in rows.range(..*before)?.rev() {
                        let id = entry?.0.value();
                        *before = id;
                        left -= 1;
                        if !check(id)? {
                            break;
                        }
                        if left == 0 {
                            finished = false;
                            break;
                        }
                    }
                }
            }
            if !finished {
                return Ok(false);
            }
            parts.pop();
            if left == 0 {
                break;
            }
        }
        if parts.is_empty() {
            found.sort_unstable_by_key(|found| std::cmp::Reverse(found.id));
        }
        Ok(parts.is_empty())
    }

    pub fn rows(&self, ids: &[u64]) -> Result<Vec<(u64, Row)>> {
        let rows = self.db.begin_read()?.open_table(ROWS)?;
        let mut found = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(row) = rows.get(id)?.and_then(|bytes| Row::decode(bytes.value())) {
                found.push((*id, row));
            }
        }
        Ok(found)
    }

    pub fn mark(&self, ids: &[u64], rolled_back: bool) -> Result<()> {
        let mut write = self.db.begin_write()?;
        write.set_durability(Durability::None).map_err(redb::Error::from)?;
        {
            let mut rows = write.open_table(ROWS)?;
            for id in ids {
                let row = rows.get(id)?.and_then(|bytes| Row::decode(bytes.value()));
                if let Some(mut row) = row {
                    row.rolled_back = rolled_back;
                    rows.insert(id, row.encode().as_slice())?;
                }
            }
        }
        write.commit()?;
        Ok(())
    }

    pub fn delete(&self, ids: &[u64]) -> Result<()> {
        let mut write = self.db.begin_write()?;
        write.set_durability(Durability::None).map_err(redb::Error::from)?;
        {
            let mut rows = write.open_table(ROWS)?;
            let mut places = write.open_table(PLACES)?;
            let mut by_user = write.open_table(BY_USER)?;
            for id in ids {
                let row = rows.remove(id)?.and_then(|bytes| Row::decode(bytes.value()));
                if let Some(row) = row {
                    places.remove((row.world, row.x >> 4, row.z >> 4, *id))?;
                    by_user.remove((row.user, *id))?;
                }
            }
        }
        write.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(std::path::PathBuf);
    impl Temp {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("cp-{name}-{}", std::process::id()));
            _ = std::fs::remove_file(&path);
            Self(path)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            _ = std::fs::remove_file(&self.0);
        }
    }

    fn row(time: u64, user: u32, action: Action, [x, y, z]: [i32; 3]) -> Row {
        let (kind, state, amount, meta) = (0, 0, 1, vec![1, 2]);
        Row { time, user, action, world: 0, x, y, z, kind, state, amount, meta, rolled_back: false }
    }
    fn all(store: &Store, filter: Filter, budget: usize) -> Vec<u64> {
        let mut search = store.search(filter);
        while !store.advance(&mut search, budget).unwrap() {}
        search.found.iter().map(|found| found.id).collect()
    }

    #[test]
    fn rows_survive_encoding() {
        let row = Row { rolled_back: true, ..row(5, 7, Action::Sign, [-1, -64, i32::MIN]) };
        assert_eq!(Row::decode(&row.encode()), Some(row));
        assert_eq!(Row::decode(&[0; 10]), None);
    }

    #[test]
    fn searches_find_the_same_in_every_way() {
        let temp = Temp::new("search");
        let mut store = Store::open(&temp.0).unwrap();
        let (a, b) = (store.user("Ann"), store.user("#tnt"));
        for n in 0..200_i32 {
            let action = if n % 2 == 0 { Action::Break } else { Action::Place };
            let user = if n % 3 == 0 { a } else { b };
            store.add(row(100 + n as u64, user, action, [n - 100, -5, n % 40 - 20]));
        }
        store.write(false).unwrap();
        let area = Area { min: [-60, -5, -20], max: [30, 10, 7] };
        for budget in [1, 7, 10_000] {
            let near = Filter {
                world: Some(0),
                area: Some(area),
                actions: vec![Action::Break],
                users: [a].into(),
                from: 130,
                until: Some(220),
                ..Filter::default()
            };
            let expected: Vec<u64> = (0..200_i32)
                .rev()
                .filter(|n| {
                    n % 6 == 0 && (30..=120).contains(n) && area.has([n - 100, -5, n % 40 - 20])
                })
                .map(|n| n as u64 + 1)
                .collect();
            assert!(!expected.is_empty());
            assert_eq!(all(&store, near.clone(), budget), expected);
            // Without a world the index of users is used.
            assert_eq!(all(&store, Filter { world: None, ..near.clone() }, budget), expected);
            let everyone = Filter { users: HashSet::new(), not_users: [b].into(), ..near };
            assert_eq!(all(&store, Filter { world: None, ..everyone }, budget), expected);
        }
    }

    #[test]
    fn reopening_marking_and_deleting() {
        let temp = Temp::new("reopen");
        {
            let mut store = Store::open(&temp.0).unwrap();
            assert_eq!(store.word("minecraft:stone"), 0);
            let (ann, changed) = store.player("Ann", "u1");
            assert!(!changed);
            store.add(row(50, ann, Action::Break, [0, 0, 0]));
            // The clock went back.
            store.add(row(40, ann, Action::Place, [0, 0, 0]));
            store.write(true).unwrap();
        }
        let mut store = Store::open(&temp.0).unwrap();
        assert_eq!((store.word("minecraft:stone"), store.word("minecraft:dirt")), (0, 1));
        assert_eq!(store.player("Anna", "u1"), (0, true));
        assert_eq!((store.find_user("ann"), store.find_user("ANNA")), (None, Some(0)));
        let rows = store.rows(&[1, 2]).unwrap();
        assert_eq!((rows[0].1.time, rows[1].1.time), (50, 50));
        store.mark(&[2], true).unwrap();
        let rolled_back = |yes| Filter { rolled_back: Some(yes), ..Filter::default() };
        assert_eq!(all(&store, rolled_back(true), 10), [2]);
        assert_eq!(all(&store, rolled_back(false), 10), [1]);
        store.delete(&[1]).unwrap();
        assert_eq!(all(&store, Filter::default(), 10), [2]);
        store.add(row(60, 0, Action::Break, [0, 0, 0]));
        store.write(false).unwrap();
        assert_eq!(all(&store, Filter::default(), 10), [3, 2]);
    }

    /// Makes a big database for testing the plugin with it:
    /// `CP_LARGE=path cargo test --release -- --ignored large`
    #[test]
    #[ignore = "only makes a file"]
    fn large() {
        let Ok(path) = std::env::var("CP_LARGE") else { return };
        let mut store = Store::open(&path).unwrap();
        let world = store.word("minecraft:overworld");
        let users = ["Ann", "Bob", "#water", "#tnt", "Cid"].map(|name| store.user(name));
        let kinds = ["stone", "dirt", "oak_planks", "water"].map(|k| store.word(&format!("minecraft:{k}")));
        let state = store.word("");
        let (count, start) = (1_000_000_u64, now() - 30 * 86_400);
        for i in 0..count {
            let spread = |n: u64| (i.wrapping_mul(n) >> 7) as i32 % 1000 - 500;
            store.add(Row {
                time: start + i * 30 * 86_400 / count,
                user: users[(i / 7 % 5) as usize],
                action: if i % 3 == 0 { Action::Place } else { Action::Break },
                world,
                x: spread(2_654_435_761),
                y: 60 + (i % 40) as i32,
                z: spread(1_640_531_527),
                kind: kinds[(i % 4) as usize],
                state,
                amount: 1,
                meta: Vec::new(),
                rolled_back: false,
            });
            if i % 5000 == 0 {
                store.write(false).unwrap();
            }
        }
        store.write(true).unwrap();
    }
}
