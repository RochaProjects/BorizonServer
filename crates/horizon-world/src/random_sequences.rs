//! Named random streams from vanilla `RandomSequences` SavedData.
use crate::nbt::Tag;
use horizon_core::random::{XoroshiroRandom, mix_stafford13, seed_from_hash};
use std::collections::BTreeMap;

const GOLDEN_RATIO: u64 = 0x9e37_79b9_7f4a_7c15;
const SILVER_RATIO: u64 = 0x6a09_e667_f3bc_c909;

#[derive(Clone, Debug)]
pub struct RandomSequences {
    salt: i32,
    include_world_seed: bool,
    include_sequence_id: bool,
    sequences: BTreeMap<String, XoroshiroRandom>,
}

impl Default for RandomSequences {
    fn default() -> Self {
        Self {
            salt: 0,
            include_world_seed: true,
            include_sequence_id: true,
            sequences: BTreeMap::new(),
        }
    }
}

fn create(id: &str, world_seed: i64, salt: i32, world: bool, with_id: bool) -> XoroshiroRandom {
    let seed = (if world { world_seed } else { 0 }) ^ i64::from(salt);
    let mut lo = seed as u64 ^ SILVER_RATIO;
    let mut hi = lo.wrapping_add(GOLDEN_RATIO);
    if with_id {
        let [a, b] = seed_from_hash(id);
        lo ^= a;
        hi ^= b;
    }
    XoroshiroRandom::from_state(mix_stafford13(lo), mix_stafford13(hi))
}

impl RandomSequences {
    /// Return the world's named stream, initializing it with vanilla's seed
    /// derivation if this sequence has not previously been used.
    pub fn get(&mut self, id: &str, world_seed: i64) -> &mut XoroshiroRandom {
        let (salt, world, with_id) = (self.salt, self.include_world_seed, self.include_sequence_id);
        self.sequences
            .entry(id.to_owned())
            .or_insert_with(|| create(id, world_seed, salt, world, with_id))
    }

    /// Vanilla `RandomSequences.CODEC` data, stored under SavedData's `data`.
    pub fn to_nbt(&self) -> Tag {
        let sequences = self
            .sequences
            .iter()
            .map(|(id, random)| {
                let (lo, hi) = random.state_words();
                (
                    id.as_str(),
                    Tag::compound([("source", Tag::LongArray(vec![lo as i64, hi as i64]))]),
                )
            })
            .collect::<Vec<_>>();
        Tag::compound([
            ("salt", Tag::Int(self.salt)),
            (
                "include_world_seed",
                Tag::Byte(i8::from(self.include_world_seed)),
            ),
            (
                "include_sequence_id",
                Tag::Byte(i8::from(self.include_sequence_id)),
            ),
            ("sequences", Tag::compound(sequences)),
        ])
    }

    pub fn from_nbt(tag: &Tag) -> Self {
        let int = |key: &str| match tag.get(key) {
            Some(Tag::Int(value)) => Some(*value),
            Some(Tag::Byte(value)) => Some(i32::from(*value)),
            _ => None,
        };
        let mut result = Self {
            salt: int("salt").unwrap_or(0),
            include_world_seed: int("include_world_seed").unwrap_or(1) != 0,
            include_sequence_id: int("include_sequence_id").unwrap_or(1) != 0,
            sequences: BTreeMap::new(),
        };
        if let Some(Tag::Compound(sequences)) = tag.get("sequences") {
            for (id, entry) in sequences {
                let words = match entry.get("source") {
                    Some(Tag::LongArray(words)) if words.len() == 2 => {
                        Some((words[0] as u64, words[1] as u64))
                    }
                    Some(Tag::List(words)) if words.len() == 2 => match (&words[0], &words[1]) {
                        (Tag::Long(lo), Tag::Long(hi)) => Some((*lo as u64, *hi as u64)),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some((lo, hi)) = words {
                    result
                        .sequences
                        .insert(id.to_string_lossy(), XoroshiroRandom::from_state(lo, hi));
                }
            }
        }
        result
    }

    /// `/random reset`: recreate one sequence from a seed (the low
    /// 32 bits act as the salt) and the include flags.
    pub fn reset(
        &mut self,
        id: &str,
        world_seed: i64,
        seed: i64,
        include_world_seed: bool,
        include_sequence_id: bool,
    ) {
        self.sequences.insert(
            id.to_owned(),
            create(
                id,
                world_seed,
                seed as i32,
                include_world_seed,
                include_sequence_id,
            ),
        );
    }

    pub fn is_empty(&self) -> bool {
        self.sequences.is_empty()
    }
}
