//! NBT, as the server writes block entities and as the plugin API gives items.

use std::collections::BTreeMap;

use pumpkin_plugin_api::{
    ItemStack,
    common::{NbtEntry, NbtTag, NbtTree},
};

/// Compounds are sorted, so equal items look equal.
#[derive(Clone, Debug, PartialEq)]
pub enum Tag {
    Byte(i8),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    Bytes(Vec<i8>),
    Text(String),
    List(Vec<Tag>),
    Compound(BTreeMap<String, Tag>),
    Ints(Vec<i32>),
    Longs(Vec<i64>),
}

/// Deeper than any item, but not so deep that the stack overflows.
const MAX_DEPTH: usize = 128;

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*head)
    }
    fn text(&mut self) -> Option<String> {
        let length = u16::from_be_bytes(self.take()?) as usize;
        let text = self.0.get(..length)?;
        self.0 = &self.0[length..];
        Some(from_mutf8(text))
    }
    fn many<T>(&mut self, one: impl Fn(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        let count = i32::from_be_bytes(self.take()?);
        (0..count).map(|_| one(self)).collect()
    }
    fn tag(&mut self, kind: u8, depth: usize) -> Option<Tag> {
        if depth > MAX_DEPTH {
            return None;
        }
        Some(match kind {
            1 => Tag::Byte(i8::from_be_bytes(self.take()?)),
            2 => Tag::Short(i16::from_be_bytes(self.take()?)),
            3 => Tag::Int(i32::from_be_bytes(self.take()?)),
            4 => Tag::Long(i64::from_be_bytes(self.take()?)),
            5 => Tag::Float(f32::from_be_bytes(self.take()?)),
            6 => Tag::Double(f64::from_be_bytes(self.take()?)),
            7 => Tag::Bytes(self.many(|r| r.take().map(i8::from_be_bytes))?),
            8 => Tag::Text(self.text()?),
            9 => {
                let [kind] = self.take()?;
                Tag::List(self.many(|r| r.tag(kind, depth + 1))?)
            }
            10 => {
                let mut entries = BTreeMap::new();
                loop {
                    let [kind] = self.take()?;
                    if kind == 0 {
                        break Tag::Compound(entries);
                    }
                    let key = self.text()?;
                    entries.insert(key, self.tag(kind, depth + 1)?);
                }
            }
            11 => Tag::Ints(self.many(|r| r.take().map(i32::from_be_bytes))?),
            12 => Tag::Longs(self.many(|r| r.take().map(i64::from_be_bytes))?),
            _ => return None,
        })
    }
}

/// Java writes characters above U+FFFF as two surrogates, and NUL as two bytes.
fn from_mutf8(bytes: &[u8]) -> String {
    let mut units = Vec::with_capacity(bytes.len());
    let mut bytes = bytes.iter().map(|byte| u16::from(*byte));
    while let Some(first) = bytes.next() {
        let mut next = || bytes.next().unwrap_or(0) & 0x3f;
        units.push(match first {
            0xe0.. => (first & 0x0f) << 12 | next() << 6 | next(),
            0xc0.. => (first & 0x1f) << 6 | next(),
            _ => first,
        });
    }
    String::from_utf16_lossy(&units)
}

fn write_text(text: &str, out: &mut Vec<u8>) {
    let mut bytes = Vec::with_capacity(text.len());
    for unit in text.encode_utf16() {
        let low = |shift: u16| 0x80 | (unit >> shift & 0x3f) as u8;
        match unit {
            1..0x80 => bytes.push(unit as u8),
            0 | 0x80..0x800 => bytes.extend([0xc0 | (unit >> 6) as u8, low(0)]),
            _ => bytes.extend([0xe0 | (unit >> 12) as u8, low(6), low(0)]),
        }
    }
    bytes.truncate(usize::from(u16::MAX));
    out.extend((bytes.len() as u16).to_be_bytes());
    out.extend(bytes);
}

fn write_many<T>(items: &[T], out: &mut Vec<u8>, mut one: impl FnMut(&T, &mut Vec<u8>)) {
    out.extend((items.len() as i32).to_be_bytes());
    items.iter().for_each(|item| one(item, out));
}

impl Tag {
    /// A compound without a name, as the server gives it.
    pub fn read(bytes: &[u8]) -> Option<Self> {
        let mut reader = Reader(bytes);
        let [kind] = reader.take()?;
        (kind == 10).then(|| reader.tag(kind, 0)).flatten()
    }

    pub fn write(&self) -> Vec<u8> {
        let mut out = vec![self.kind()];
        self.write_to(&mut out);
        out
    }

    const fn kind(&self) -> u8 {
        match self {
            Self::Byte(_) => 1,
            Self::Short(_) => 2,
            Self::Int(_) => 3,
            Self::Long(_) => 4,
            Self::Float(_) => 5,
            Self::Double(_) => 6,
            Self::Bytes(_) => 7,
            Self::Text(_) => 8,
            Self::List(_) => 9,
            Self::Compound(_) => 10,
            Self::Ints(_) => 11,
            Self::Longs(_) => 12,
        }
    }

    fn write_to(&self, out: &mut Vec<u8>) {
        match self {
            Self::Byte(v) => out.extend(v.to_be_bytes()),
            Self::Short(v) => out.extend(v.to_be_bytes()),
            Self::Int(v) => out.extend(v.to_be_bytes()),
            Self::Long(v) => out.extend(v.to_be_bytes()),
            Self::Float(v) => out.extend(v.to_be_bytes()),
            Self::Double(v) => out.extend(v.to_be_bytes()),
            Self::Bytes(v) => write_many(v, out, |n, out| out.extend(n.to_be_bytes())),
            Self::Text(v) => write_text(v, out),
            Self::List(v) => {
                out.push(v.first().map_or(0, Self::kind));
                write_many(v, out, |tag, out| tag.write_to(out));
            }
            Self::Compound(v) => {
                for (key, tag) in v {
                    out.push(tag.kind());
                    write_text(key, out);
                    tag.write_to(out);
                }
                out.push(0);
            }
            Self::Ints(v) => write_many(v, out, |n, out| out.extend(n.to_be_bytes())),
            Self::Longs(v) => write_many(v, out, |n, out| out.extend(n.to_be_bytes())),
        }
    }

    pub fn get(&self, key: &str) -> Option<&Self> {
        if let Self::Compound(entries) = self { entries.get(key) } else { None }
    }
    pub fn set(&mut self, key: &str, tag: Self) {
        if let Self::Compound(entries) = self {
            entries.insert(key.to_owned(), tag);
        }
    }
    pub fn remove(&mut self, key: &str) {
        if let Self::Compound(entries) = self {
            entries.remove(key);
        }
    }

    fn from_tree(tree: &NbtTree, index: u32) -> Option<Self> {
        let all = |indexes: &[u32]| -> Option<Vec<Self>> {
            indexes.iter().map(|i| Self::from_tree(tree, *i)).collect()
        };
        Some(match tree.tags.get(index as usize)? {
            NbtTag::Byte(v) => Self::Byte(*v),
            NbtTag::Short(v) => Self::Short(*v),
            NbtTag::Int(v) => Self::Int(*v),
            NbtTag::Long(v) => Self::Long(*v),
            NbtTag::Float(v) => Self::Float(*v),
            NbtTag::Double(v) => Self::Double(*v),
            NbtTag::ByteArray(v) => Self::Bytes(v.clone()),
            NbtTag::StringTag(v) => Self::Text(v.clone()),
            NbtTag::ListTag(v) => Self::List(all(v)?),
            NbtTag::Compound(v) => Self::Compound(
                v.iter()
                    .map(|e| Some((e.key.clone(), Self::from_tree(tree, e.value)?)))
                    .collect::<Option<_>>()?,
            ),
            NbtTag::IntArray(v) => Self::Ints(v.clone()),
            NbtTag::LongArray(v) => Self::Longs(v.clone()),
        })
    }

    fn add_to(&self, tags: &mut Vec<NbtTag>) -> u32 {
        let tag = match self {
            Self::Byte(v) => NbtTag::Byte(*v),
            Self::Short(v) => NbtTag::Short(*v),
            Self::Int(v) => NbtTag::Int(*v),
            Self::Long(v) => NbtTag::Long(*v),
            Self::Float(v) => NbtTag::Float(*v),
            Self::Double(v) => NbtTag::Double(*v),
            Self::Bytes(v) => NbtTag::ByteArray(v.clone()),
            Self::Text(v) => NbtTag::StringTag(v.clone()),
            Self::List(v) => NbtTag::ListTag(v.iter().map(|tag| tag.add_to(tags)).collect()),
            Self::Compound(v) => NbtTag::Compound(
                v.iter()
                    .map(|(key, tag)| NbtEntry { key: key.clone(), value: tag.add_to(tags) })
                    .collect(),
            ),
            Self::Ints(v) => NbtTag::IntArray(v.clone()),
            Self::Longs(v) => NbtTag::LongArray(v.clone()),
        };
        tags.push(tag);
        tags.len() as u32 - 1
    }
}

/// A kind of item: its id and all its components, without how many there are.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Item {
    pub id: String,
    /// Empty for items that hoppers moved, of which only the id is known.
    pub nbt: Vec<u8>,
}

impl Item {
    pub async fn of(stack: &ItemStack) -> Self {
        let id = stack.get_registry_key().await;
        let id = if id.contains(':') { id } else { format!("minecraft:{id}") };
        let tree = stack.to_nbt().await.ok().flatten();
        let mut tag = tree.and_then(|tree| Tag::from_tree(&tree, tree.root));
        if let Some(tag) = &mut tag {
            tag.remove("count");
        }
        Self { id, nbt: tag.map(|tag| tag.write()).unwrap_or_default() }
    }

    pub fn stack(&self, count: u32) -> Option<ItemStack> {
        let plain = || Tag::Compound([("id".to_owned(), Tag::Text(self.id.clone()))].into());
        let mut tag = Tag::read(&self.nbt).unwrap_or_else(plain);
        tag.set("count", Tag::Int(count as i32));
        let mut tags = Vec::new();
        let root = tag.add_to(&mut tags);
        ItemStack::from_nbt(&NbtTree { root, tags })
    }

    /// The enchantments and the name, for looking at the item in chat.
    pub fn details(&self) -> Vec<String> {
        let mut details = Vec::new();
        let tag = Tag::read(&self.nbt);
        let Some(components) = tag.as_ref().and_then(|tag| tag.get("components")) else {
            return details;
        };
        for key in ["minecraft:enchantments", "minecraft:stored_enchantments"] {
            if let Some(Tag::Compound(enchantments)) = components.get(key) {
                for (id, level) in enchantments {
                    let id = id.strip_prefix("minecraft:").unwrap_or(id);
                    details.push(match level {
                        Tag::Int(level) => format!("{id} {level}"),
                        _ => id.to_owned(),
                    });
                }
            }
        }
        details
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_survives_writing() {
        let all = Tag::List(vec![Tag::Compound(
            [
                ("a", Tag::Byte(-1)),
                ("b", Tag::Short(2)),
                ("c", Tag::Int(3)),
                ("d", Tag::Long(i64::MIN)),
                ("e", Tag::Float(0.1)),
                ("f", Tag::Double(0.1)),
                ("g", Tag::Bytes(vec![1, -1])),
                ("h", Tag::Text("é\u{0}😀日本".into())),
                ("i", Tag::Ints(vec![4])),
                ("j", Tag::Longs(vec![5])),
                ("k", Tag::List(vec![])),
            ]
            .map(|(key, tag)| (key.to_owned(), tag))
            .into(),
        )]);
        let root = Tag::Compound([("all".to_owned(), all)].into());
        let bytes = root.write();
        assert_eq!(Tag::read(&bytes), Some(root.clone()));
        for end in 0..bytes.len() {
            assert_eq!(Tag::read(&bytes[..end]), None);
        }
        let mut tags = Vec::new();
        let index = root.add_to(&mut tags);
        assert_eq!(Tag::from_tree(&NbtTree { root: index, tags }, index), Some(root));
    }

    #[test]
    fn java_writes_emoji_as_surrogates() {
        let mut out = Vec::new();
        write_text("😀", &mut out);
        assert_eq!(out, [0, 6, 0xed, 0xa0, 0xbd, 0xed, 0xb8, 0x80]);
    }
}
