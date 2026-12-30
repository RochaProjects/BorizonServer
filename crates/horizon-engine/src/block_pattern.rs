//! `BlockPattern`: a grid of block predicates found in the world in any of
//! its 24 orientations (upright, upside down, lying flat, turned sideways).
//! The wither and the golems are built from these. Ported from the
//! reference line's `block_pattern.rs`.
use horizon_core::geometry::Direction;

/// A grid of predicate keys: `aisles[z][y]` is a row whose chars are the `x`
/// cells (`BlockPatternBuilder.aisle`). A space matches anything.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BlockPattern {
    pub(crate) aisles: &'static [&'static [&'static str]],
}

/// `WitherSkullBlock.getOrCreateWitherFull`: '^' a wither skeleton skull,
/// '#' a wither summon base block, '~' air.
pub(crate) const WITHER_FULL: BlockPattern = BlockPattern {
    aisles: &[&["^^^", "###", "~#~"]],
};
/// `CarvedPumpkinBlock.getOrCreateSnowGolemFull`: '^' a carved pumpkin or
/// jack o'lantern, '#' a snow block.
pub(crate) const SNOW_GOLEM_FULL: BlockPattern = BlockPattern {
    aisles: &[&["^", "#", "#"]],
};
/// `CarvedPumpkinBlock.getOrCreateIronGolemFull`: '^' the head, '#' an iron
/// block, '~' air beside the arms and legs.
pub(crate) const IRON_GOLEM_FULL: BlockPattern = BlockPattern {
    aisles: &[&["~^~", "###", "~#~"]],
};

/// `BlockPattern.BlockPatternMatch`: where a pattern was found and how it
/// is turned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PatternMatch {
    pub(crate) front_top_left: [i32; 3],
    pub(crate) forwards: Direction,
    pub(crate) up: Direction,
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) depth: i32,
}

impl PatternMatch {
    /// `BlockPatternMatch.getBlock(x, y, z)`'s position.
    pub(crate) fn block(&self, x: i32, y: i32, z: i32) -> [i32; 3] {
        translate_and_rotate(self.front_top_left, self.forwards, self.up, x, y, z)
    }
    /// The front layer, column by column (`clearPatternBlocks` and
    /// `updatePatternBlocks` visit the cells in this order).
    pub(crate) fn front_cells(&self) -> Vec<[i32; 3]> {
        (0..self.width)
            .flat_map(|x| (0..self.height).map(move |y| (x, y)))
            .map(|(x, y)| self.block(x, y, 0))
            .collect()
    }
}

/// `BlockPattern.translateAndRotate`: `x` runs along forwards × up, `y`
/// down against up, `z` along forwards.
fn translate_and_rotate(
    pos: [i32; 3],
    forwards: Direction,
    up: Direction,
    x: i32,
    y: i32,
    z: i32,
) -> [i32; 3] {
    let f = forwards.normal();
    let u = up.normal();
    let right = [
        f[1] * u[2] - f[2] * u[1],
        f[2] * u[0] - f[0] * u[2],
        f[0] * u[1] - f[1] * u[0],
    ];
    std::array::from_fn(|i| pos[i] - u[i] * y + right[i] * x + f[i] * z)
}

impl BlockPattern {
    fn width(&self) -> i32 {
        self.aisles
            .first()
            .and_then(|a| a.first())
            .map_or(0, |row| row.len() as i32)
    }
    fn height(&self) -> i32 {
        self.aisles.first().map_or(0, |a| a.len() as i32)
    }
    fn depth(&self) -> i32 {
        self.aisles.len() as i32
    }
    /// `BlockPattern.matches`: every cell of the pattern with its front top
    /// left at `corner`, turned by `forwards` and `up`, passes
    /// `test(key, pos)`.
    fn matches(
        &self,
        corner: [i32; 3],
        forwards: Direction,
        up: Direction,
        test: &mut impl FnMut(char, [i32; 3]) -> bool,
    ) -> Option<PatternMatch> {
        for x in 0..self.width() {
            for y in 0..self.height() {
                for z in 0..self.depth() {
                    let key = self.aisles[z as usize][y as usize]
                        .as_bytes()
                        .get(x as usize)
                        .map_or(' ', |&b| b as char);
                    if key != ' ' && !test(key, translate_and_rotate(corner, forwards, up, x, y, z))
                    {
                        return None;
                    }
                }
            }
        }
        Some(PatternMatch {
            front_top_left: corner,
            forwards,
            up,
            width: self.width(),
            height: self.height(),
            depth: self.depth(),
        })
    }
    /// `BlockPattern.find`: the first match whose front top left corner
    /// lies in the cube from `pos` to `pos + size - 1` (x fastest, then y,
    /// then z), trying every forwards and up pair (`Direction.values()`
    /// order) that is not along one axis.
    pub(crate) fn find(
        &self,
        pos: [i32; 3],
        mut test: impl FnMut(char, [i32; 3]) -> bool,
    ) -> Option<PatternMatch> {
        let size = self.width().max(self.height()).max(self.depth());
        for dz in 0..size {
            for dy in 0..size {
                for dx in 0..size {
                    let corner = [pos[0] + dx, pos[1] + dy, pos[2] + dz];
                    for forwards in Direction::ALL {
                        for up in Direction::ALL {
                            if up == forwards || up == forwards.opposite() {
                                continue;
                            }
                            if let Some(m) = self.matches(corner, forwards, up, &mut test) {
                                return Some(m);
                            }
                        }
                    }
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A world of named blocks; anything not listed is air.
    fn world(blocks: &[([i32; 3], char)]) -> HashMap<[i32; 3], char> {
        blocks.iter().copied().collect()
    }
    /// Each key tests for its own char in the fixture, '~' for air.
    fn finder(w: &HashMap<[i32; 3], char>) -> impl FnMut(char, [i32; 3]) -> bool + '_ {
        move |key, p| match key {
            '~' => !w.contains_key(&p),
            k => w.get(&p) == Some(&k),
        }
    }

    #[test]
    fn iron_golem_t_upright_and_flat() {
        // Upright T along X at y=64..66, head placed last at (0,66,0).
        let upright = world(&[
            ([0, 66, 0], '^'),
            ([-1, 65, 0], '#'),
            ([0, 65, 0], '#'),
            ([1, 65, 0], '#'),
            ([0, 64, 0], '#'),
        ]);
        let found = IRON_GOLEM_FULL
            .find([0, 66, 0], finder(&upright))
            .expect("upright iron golem");
        assert_eq!(found.block(1, 2, 0), [0, 64, 0]);
        assert_eq!(found.front_cells().len(), 9);
        // A block beside the leg breaks the pattern ('~' must be air).
        let blocked = world(&[
            ([0, 66, 0], '^'),
            ([-1, 65, 0], '#'),
            ([0, 65, 0], '#'),
            ([1, 65, 0], '#'),
            ([0, 64, 0], '#'),
            ([1, 64, 0], '#'),
        ]);
        // The extra block is itself a valid arm in another orientation
        // only if a head tops it; here no orientation completes.
        assert!(IRON_GOLEM_FULL.find([0, 66, 0], finder(&blocked)).is_none());
    }

    #[test]
    fn snow_golem_column_and_wither_t() {
        let snow = world(&[([2, 66, 2], '^'), ([2, 65, 2], '#'), ([2, 64, 2], '#')]);
        let found = SNOW_GOLEM_FULL
            .find([2, 66, 2], finder(&snow))
            .expect("snow golem");
        assert_eq!(found.block(0, 2, 0), [2, 64, 2]);

        let wither = world(&[
            ([-1, 66, 0], '^'),
            ([0, 66, 0], '^'),
            ([1, 66, 0], '^'),
            ([-1, 65, 0], '#'),
            ([0, 65, 0], '#'),
            ([1, 65, 0], '#'),
            ([0, 64, 0], '#'),
        ]);
        let found = WITHER_FULL
            .find([1, 66, 0], finder(&wither))
            .expect("wither");
        assert_eq!(found.block(1, 2, 0), [0, 64, 0]);
        // Missing one skull: nothing.
        let short = world(&[
            ([-1, 66, 0], '^'),
            ([0, 66, 0], '^'),
            ([-1, 65, 0], '#'),
            ([0, 65, 0], '#'),
            ([1, 65, 0], '#'),
            ([0, 64, 0], '#'),
        ]);
        assert!(WITHER_FULL.find([0, 66, 0], finder(&short)).is_none());
    }
}
