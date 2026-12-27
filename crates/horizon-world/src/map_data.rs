//! Filled maps (`MapItemSavedData`): the saved picture, its decorations and
//! holders, the render while held (`MapItem.update`) and the per-holder
//! update packet. Persistence is `data/minecraft/maps/<id>.dat` plus
//! `maps/last_id.dat`, through [`WorldSavedData`].
//!
//! Ported from the reference line's integrated-game maps; banner/frame
//! markers are read and re-saved and cartography scale/lock copies are
//! made here, but toggling a banner with a map, framed maps and
//! exploration previews are later slices.
use crate::{
    fluid::FluidTemplate,
    level::{Behaviours, LevelAccess},
    nbt::Tag,
    world_saved_data::WorldSavedData,
};
use horizon_core::{geometry::Direction, position::BlockPos};
use std::{
    collections::{HashMap, HashSet},
    io,
};

/// What a decoration is filed under in `MapItemSavedData.decorations`: a
/// player's marker by holder id, a banner at a position, a framed map's
/// frame by entity id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecorationKey {
    Player(u32),
    Banner([i32; 3]),
    Frame(i32),
}

/// A decoration (`MapDecoration`): sprite, map position (-128..127, half
/// pixels), rotation (0..15) and name, filed under its key.
#[derive(Clone, Debug, PartialEq)]
pub struct Decoration {
    pub sprite: &'static str,
    pub x: i8,
    pub y: i8,
    pub rot: u8,
    pub name: Option<String>,
    pub key: DecorationKey,
}

/// `MapBanner`: a banner a map marks, as `banners` saves it.
#[derive(Clone, Debug, PartialEq)]
pub struct MapBanner {
    pub pos: [i32; 3],
    /// `DyeColor.getName` of the banner's base colour.
    pub color: String,
    pub name: Option<String>,
}
impl MapBanner {
    fn sprite(&self) -> &'static str {
        decoration_sprite(&format!("banner_{}", self.color)).unwrap_or(BANNER_WHITE)
    }
    fn to_nbt(&self) -> Tag {
        let mut entries = vec![
            ("pos", Tag::IntArray(self.pos.to_vec())),
            ("color", Tag::String(self.color.as_str().into())),
        ];
        if let Some(name) = &self.name {
            entries.push(("name", Tag::String(name.as_str().into())));
        }
        Tag::compound(entries)
    }
    fn from_nbt(tag: &Tag) -> Option<Self> {
        // DyeColor.CODEC is read leniently: white when missing or unknown.
        let color = text(tag.get("color"))
            .filter(|c| decoration_sprite(&format!("banner_{c}")).is_some())
            .unwrap_or_else(|| "white".to_owned());
        Some(Self {
            pos: block_pos(tag.get("pos"))?,
            color,
            name: text(tag.get("name")),
        })
    }
}

/// `MapFrame`: an item frame a map hangs in, as `frames` saves it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MapFrame {
    pub pos: [i32; 3],
    /// The frame's `Direction.get2DDataValue` times 90.
    pub rotation: i32,
    pub entity_id: i32,
}
impl MapFrame {
    fn to_nbt(self) -> Tag {
        Tag::compound([
            ("pos", Tag::IntArray(self.pos.to_vec())),
            ("rotation", Tag::Int(self.rotation)),
            ("entity_id", Tag::Int(self.entity_id)),
        ])
    }
    fn from_nbt(tag: &Tag) -> Option<Self> {
        let int = |k: &str| match tag.get(k) {
            Some(Tag::Int(v)) => Some(*v),
            _ => None,
        };
        Some(Self {
            pos: block_pos(tag.get("pos"))?,
            rotation: int("rotation")?,
            entity_id: int("entity_id")?,
        })
    }
}

/// `BlockPos.CODEC`: three ints, as an int array or a list.
fn block_pos(tag: Option<&Tag>) -> Option<[i32; 3]> {
    match tag? {
        Tag::IntArray(v) if v.len() == 3 => Some([v[0], v[1], v[2]]),
        Tag::List(l) if l.len() == 3 => {
            let int = |t: &Tag| match t {
                Tag::Int(v) => Some(*v),
                _ => None,
            };
            Some([int(&l[0])?, int(&l[1])?, int(&l[2])?])
        }
        _ => None,
    }
}

fn text(tag: Option<&Tag>) -> Option<String> {
    match tag {
        Some(Tag::String(s)) => Some(s.to_string_lossy()),
        _ => None,
    }
}

const PLAYER: &str = "map/decorations/player";
const FRAME: &str = "map/decorations/frame";
const BANNER_WHITE: &str = "map/decorations/white_banner";
const PLAYER_OFF_MAP: &str = "map/decorations/player_off_map";
const PLAYER_OFF_LIMITS: &str = "map/decorations/player_off_limits";

/// `MapDecorationTypes`: (type, sprite).
const DECORATION_TYPES: [(&str, &str); 40] = [
    ("player", "map/decorations/player"),
    ("frame", "map/decorations/frame"),
    ("red_marker", "map/decorations/red_marker"),
    ("blue_marker", "map/decorations/blue_marker"),
    ("target_x", "map/decorations/target_x"),
    ("target_point", "map/decorations/target_point"),
    ("player_off_map", "map/decorations/player_off_map"),
    ("player_off_limits", "map/decorations/player_off_limits"),
    ("mansion", "map/decorations/woodland_mansion"),
    ("monument", "map/decorations/ocean_monument"),
    ("banner_white", "map/decorations/white_banner"),
    ("banner_orange", "map/decorations/orange_banner"),
    ("banner_magenta", "map/decorations/magenta_banner"),
    ("banner_light_blue", "map/decorations/light_blue_banner"),
    ("banner_yellow", "map/decorations/yellow_banner"),
    ("banner_lime", "map/decorations/lime_banner"),
    ("banner_pink", "map/decorations/pink_banner"),
    ("banner_gray", "map/decorations/gray_banner"),
    ("banner_light_gray", "map/decorations/light_gray_banner"),
    ("banner_cyan", "map/decorations/cyan_banner"),
    ("banner_purple", "map/decorations/purple_banner"),
    ("banner_blue", "map/decorations/blue_banner"),
    ("banner_brown", "map/decorations/brown_banner"),
    ("banner_green", "map/decorations/green_banner"),
    ("banner_red", "map/decorations/red_banner"),
    ("banner_black", "map/decorations/black_banner"),
    ("red_x", "map/decorations/red_x"),
    ("village_desert", "map/decorations/desert_village"),
    ("village_plains", "map/decorations/plains_village"),
    ("village_savanna", "map/decorations/savanna_village"),
    ("village_snowy", "map/decorations/snowy_village"),
    ("village_taiga", "map/decorations/taiga_village"),
    ("jungle_temple", "map/decorations/jungle_temple"),
    ("swamp_hut", "map/decorations/swamp_hut"),
    ("trial_chambers", "map/decorations/trial_chambers"),
    ("abandoned_camp", "map/decorations/abandoned_camp"),
    ("ancient_city", "map/decorations/ancient_city"),
    ("desert_pyramid", "map/decorations/desert_pyramid"),
    ("mineshaft", "map/decorations/mineshaft"),
    ("ocean_ruin_warm", "map/decorations/warm_ocean_ruins"),
];

/// The sprite of a decoration type, as its registry names it.
pub fn decoration_sprite(id: &str) -> Option<&'static str> {
    let name = id.strip_prefix("minecraft:").unwrap_or(id);
    DECORATION_TYPES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, sprite)| *sprite)
}

/// The type a decoration's sprite stands for, as its registry names it.
pub fn decoration_type(sprite: &str) -> Option<&'static str> {
    DECORATION_TYPES
        .iter()
        .find(|(_, s)| *s == sprite)
        .map(|(name, _)| *name)
}

/// A player carrying a map (`MapItemSavedData.HoldingPlayer`): the column
/// sweep's step, and what changed since the last update packet it was sent.
struct Holder {
    who: u32,
    /// The last tick it carried the map.
    carried: i64,
    step: i32,
    /// The changed pixels' box (min x, min y, max x, max y).
    dirty: Option<[i32; 4]>,
    decorations: bool,
    tick: u32,
    /// Wore map invisibility gear on its last tick.
    invisible: bool,
}
impl Holder {
    fn new(who: u32) -> Self {
        Self {
            who,
            carried: 0,
            step: 0,
            dirty: Some([0, 0, 127, 127]),
            decorations: true,
            tick: 0,
            invisible: false,
        }
    }
}

/// One decoration as an update packet carries it; `kind` is the
/// `minecraft:map_decoration_type` registry id.
#[derive(Clone, Debug, PartialEq)]
pub struct DecorationData {
    pub kind: i32,
    pub x: i8,
    pub y: i8,
    pub rot: i8,
    pub name: Option<String>,
}

/// The changed pixels' box of an update packet.
#[derive(Clone, Debug, PartialEq)]
pub struct MapPatchData {
    pub start_x: i32,
    pub start_y: i32,
    pub width: i32,
    pub height: i32,
    pub colors: Vec<u8>,
}

/// `ClientboundMapItemDataPacket`'s payload for one holder.
#[derive(Clone, Debug, PartialEq)]
pub struct MapUpdate {
    pub map_id: i32,
    pub scale: i8,
    pub locked: bool,
    pub decorations: Option<Vec<DecorationData>>,
    pub patch: Option<MapPatchData>,
}

/// A filled map's saved data (`MapItemSavedData`).
pub struct MapData {
    pub center: [i32; 2],
    pub scale: u8,
    pub dimension: String,
    pub locked: bool,
    pub tracking: bool,
    pub unlimited: bool,
    pub colors: Vec<u8>,
    pub decorations: Vec<Decoration>,
    /// `bannerMarkers` and `frameMarkers` (`banners`, `frames` when saved).
    pub banners: Vec<MapBanner>,
    pub frames: Vec<MapFrame>,
    holders: Vec<Holder>,
    /// Changed since the last save.
    dirty: bool,
}

impl MapData {
    /// `MapItemSavedData.createFresh`: centred on the scale's grid cell.
    pub fn fresh(x: f64, z: f64, scale: u8, dimension: &str) -> Self {
        let size = 128 * (1 << scale);
        let cell = |v: f64| (v.floor() as i32 + 64).div_euclid(size) * size + size / 2 - 64;
        Self {
            center: [cell(x), cell(z)],
            scale,
            dimension: dimension.to_owned(),
            locked: false,
            tracking: true,
            unlimited: false,
            colors: vec![0; 128 * 128],
            decorations: Vec::new(),
            banners: Vec::new(),
            frames: Vec::new(),
            holders: Vec::new(),
            dirty: true,
        }
    }

    /// `MapItemSavedData.scaled`: a fresh map one scale up around the
    /// same centre (re-centred on the coarser grid cell), blank, keeping
    /// the tracking flags.
    pub fn scaled(&self) -> MapData {
        let mut m = MapData::fresh(
            f64::from(self.center[0]),
            f64::from(self.center[1]),
            (self.scale + 1).min(4),
            &self.dimension,
        );
        m.tracking = self.tracking;
        m.unlimited = self.unlimited;
        m
    }

    /// `MapItemSavedData.locked`: the same centre, pixels, banner markers
    /// and decorations, locked (the frame markers are not copied).
    pub fn locked_copy(&self) -> MapData {
        let mut m = MapData::fresh(
            f64::from(self.center[0]),
            f64::from(self.center[1]),
            self.scale,
            &self.dimension,
        );
        m.center = self.center;
        m.colors = self.colors.clone();
        m.banners = self.banners.clone();
        m.decorations = self.decorations.clone();
        m.tracking = self.tracking;
        m.unlimited = self.unlimited;
        m.locked = true;
        m
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn mark_saved(&mut self) {
        self.dirty = false;
    }

    /// `MapItemSavedData.updateColor` with `setColorsDirty`: every holder's
    /// next packet carries the pixel. True when the pixel changed.
    pub fn update_color(&mut self, x: i32, y: i32, color: u8) -> bool {
        let i = (x + y * 128) as usize;
        if self.colors[i] == color {
            return false;
        }
        self.colors[i] = color;
        self.dirty = true;
        for h in &mut self.holders {
            h.dirty = Some(match h.dirty {
                Some([x0, y0, x1, y1]) => [x0.min(x), y0.min(y), x1.max(x), y1.max(y)],
                None => [x, y, x, y],
            });
        }
        true
    }

    fn holder(&mut self, who: u32) -> &mut Holder {
        let i = match self.holders.iter().position(|h| h.who == who) {
            Some(i) => i,
            None => {
                self.holders.push(Holder::new(who));
                self.holders.len() - 1
            }
        };
        &mut self.holders[i]
    }

    /// The holders that no longer carry the map go, and their markers with
    /// them (`tickCarriedBy`'s removeDecoration).
    fn drop_holders(&mut self, now: i64) {
        self.holders.retain(|h| h.carried + 1 >= now);
        let holders = &self.holders;
        let before = self.decorations.len();
        self.decorations.retain(|d| match &d.key {
            DecorationKey::Player(w) => holders.iter().any(|h| h.who == *w),
            _ => true,
        });
        if self.decorations.len() != before {
            self.decorations_changed();
        }
    }

    /// setDecorationsDirty.
    fn decorations_changed(&mut self) {
        for h in &mut self.holders {
            h.decorations = true;
        }
    }

    /// `MapItemSavedData.removeDecoration`.
    pub fn remove_decoration(&mut self, key: DecorationKey) {
        self.decorations.retain(|d| d.key != key);
        self.decorations_changed();
    }

    /// `MapItemSavedData.addDecoration` with
    /// `calculateDecorationLocationAndType` and `calculateRotation`.
    #[allow(clippy::too_many_arguments)]
    pub fn add_decoration(
        &mut self,
        sprite: &'static str,
        game_time: Option<i64>,
        key: DecorationKey,
        x_pos: f64,
        z_pos: f64,
        y_rot: f64,
        name: Option<String>,
    ) {
        let scaling = (1 << self.scale) as f32;
        let dx = (x_pos - f64::from(self.center[0])) as f32 / scaling;
        let dz = (z_pos - f64::from(self.center[1])) as f32 / scaling;
        let inside = (-63.0..=63.0).contains(&dx) && (-63.0..=63.0).contains(&dz);
        let shown = if sprite != PLAYER {
            (inside || self.unlimited).then_some(sprite)
        } else if inside {
            Some(sprite)
        } else if dx.abs() < 320.0 && dz.abs() < 320.0 {
            Some(PLAYER_OFF_MAP)
        } else {
            self.unlimited.then_some(PLAYER_OFF_LIMITS)
        };
        let Some(sprite) = shown else {
            self.remove_decoration(key);
            return;
        };
        let spinning = self.dimension == "minecraft:the_nether" && game_time.is_some();
        let decoration = Decoration {
            sprite,
            x: clamp_map_coordinate(dx),
            y: clamp_map_coordinate(dz),
            rot: decoration_rotation(spinning, game_time.unwrap_or(0), y_rot),
            name,
            key,
        };
        match self
            .decorations
            .iter()
            .position(|d| d.key == decoration.key)
        {
            Some(i) if self.decorations[i] == decoration => {}
            Some(i) => {
                self.decorations[i] = decoration;
                self.decorations_changed();
            }
            None => {
                self.decorations.push(decoration);
                self.decorations_changed();
            }
        }
    }

    /// `MapItemSavedData.tickCarriedBy` for the player `who` carrying this
    /// map at `pos` in dimension `dimension`, facing `yaw`. `invisible` is
    /// whether they wear map invisibility gear.
    pub fn tick_carried_by(
        &mut self,
        who: u32,
        now: i64,
        pos: [f64; 2],
        yaw: f64,
        dimension: &str,
        invisible: bool,
    ) {
        let h = self.holder(who);
        h.carried = now;
        h.invisible = invisible;
        self.drop_holders(now);
        if self.tracking && self.dimension == dimension {
            self.add_decoration(
                PLAYER,
                Some(now),
                DecorationKey::Player(who),
                pos[0],
                pos[1],
                yaw,
                None,
            );
        } else if self
            .decorations
            .iter()
            .any(|d| d.key == DecorationKey::Player(who))
        {
            self.remove_decoration(DecorationKey::Player(who));
        }
        // tickCarriedBy's check on every other holder: one wearing map
        // invisibility gear has no marker.
        let hidden: Vec<u32> = self
            .holders
            .iter()
            .filter(|h| h.who != who && h.invisible)
            .map(|h| h.who)
            .collect();
        for w in hidden {
            self.remove_decoration(DecorationKey::Player(w));
        }
    }

    /// `HoldingPlayer.nextUpdatePacket` for `who`: the changed pixels, and
    /// the decorations (at most every 5th call while they changed). `kind`
    /// resolves a decoration type name to its registry id.
    pub fn update_packet(
        &mut self,
        id: i32,
        who: u32,
        kind: impl Fn(&str) -> Option<i32>,
    ) -> Option<MapUpdate> {
        let h = self.holders.iter_mut().find(|h| h.who == who)?;
        let patch = h.dirty.take().map(|[x0, y0, x1, y1]| {
            let (width, height) = (x1 + 1 - x0, y1 + 1 - y0);
            let mut colors = Vec::with_capacity((width * height) as usize);
            for y in 0..height {
                for x in 0..width {
                    colors.push(self.colors[(x0 + x + (y0 + y) * 128) as usize]);
                }
            }
            MapPatchData {
                start_x: x0,
                start_y: y0,
                width,
                height,
                colors,
            }
        });
        let decorations = if h.decorations && {
            let due = h.tick % 5 == 0;
            h.tick += 1;
            due
        } {
            h.decorations = false;
            Some(
                self.decorations
                    .iter()
                    .filter_map(|d| {
                        Some(DecorationData {
                            kind: kind(decoration_type(d.sprite)?)?,
                            x: d.x,
                            y: d.y,
                            rot: d.rot as i8,
                            name: d.name.clone(),
                        })
                    })
                    .collect(),
            )
        } else {
            None
        };
        (patch.is_some() || decorations.is_some()).then_some(MapUpdate {
            map_id: id,
            scale: self.scale as i8,
            locked: self.locked,
            decorations,
            patch,
        })
    }

    /// `MapItem.update` for the player `who` holding this map at `pos`
    /// (x, z) in the map's own dimension: dominant map colour per pixel,
    /// height and water-depth shading, the dithered edge, dirt/stone noise
    /// under a ceiling. One column sweep step per call, as vanilla.
    pub fn update_map(
        &mut self,
        who: u32,
        pos: [f64; 2],
        behaviours: &Behaviours,
        level: &dyn LevelAccess,
        has_ceiling: bool,
    ) {
        if self.locked {
            return;
        }
        let scale = 1i32 << self.scale;
        let [cx, cz] = self.center;
        let px = (pos[0] - f64::from(cx)).floor() as i32 / scale + 64;
        let pz = (pos[1] - f64::from(cz)).floor() as i32 / scale + 64;
        let mut radius = 128 / scale;
        if has_ceiling {
            radius /= 2;
        }
        let h = self.holder(who);
        h.step += 1;
        let step = h.step;
        let mut changes: Vec<(i32, i32, u8)> = Vec::new();
        let mut consecutive = false;
        for img_x in px - radius + 1..px + radius {
            if (img_x & 15) != (step & 15) && !consecutive {
                continue;
            }
            consecutive = false;
            let mut previous_height = 0.0f64;
            for img_y in pz - radius - 1..pz + radius {
                if !(0..128).contains(&img_x) || !(-1..128).contains(&img_y) {
                    continue;
                }
                let d2 = (img_x - px).pow(2) + (img_y - pz).pow(2);
                let dither_black = d2 > (radius - 2) * (radius - 2);
                let min_x = (cx / scale + img_x - 64) * scale;
                let min_z = (cz / scale + img_y - 64) * scale;
                if !level.is_loaded(BlockPos::new(min_x, 0, min_z)) {
                    continue;
                }
                let mut counts: Vec<(u8, u32)> = Vec::new();
                let mut add = |c: u8, n: u32| match counts.iter_mut().find(|e| e.0 == c) {
                    Some(e) => e.1 += n,
                    None => counts.push((c, n)),
                };
                let mut water_depth = 0i32;
                let mut height = 0.0f64;
                if has_ceiling {
                    let mut noise = min_x.wrapping_add(min_z.wrapping_mul(231_871));
                    noise = noise
                        .wrapping_mul(noise)
                        .wrapping_mul(31_287_121)
                        .wrapping_add(noise.wrapping_mul(11));
                    // Dirt (10) or stone (11) noise under a ceiling.
                    if noise >> 20 & 1 == 0 {
                        add(10, 10);
                    } else {
                        add(11, 100);
                    }
                    height = 100.0;
                } else {
                    for dx in 0..scale {
                        for dz in 0..scale {
                            let (x, z) = (min_x + dx, min_z + dz);
                            let (color, y, depth) = column_sample(behaviours, level, x, z);
                            water_depth += depth;
                            height += f64::from(y) / f64::from(scale * scale);
                            add(color, 1);
                        }
                    }
                }
                water_depth /= scale * scale;
                // Multisets.copyHighestCountFirst: the most common, first
                // seen on ties.
                let best = counts
                    .iter()
                    .fold(None::<(u8, u32)>, |acc, &(c, n)| match acc {
                        Some((_, bn)) if bn >= n => acc,
                        _ => Some((c, n)),
                    })
                    .map_or(0, |e| e.0);
                let parity = f64::from((img_x + img_y) & 1);
                let brightness = if best == 12 {
                    let diff = f64::from(water_depth) * 0.1 + parity * 0.2;
                    if diff < 0.5 {
                        2
                    } else if diff > 0.9 {
                        0
                    } else {
                        1
                    }
                } else {
                    let diff = (height - previous_height) * 4.0 / f64::from(scale + 4)
                        + (parity - 0.5) * 0.4;
                    if diff > 0.6 {
                        2
                    } else if diff < -0.6 {
                        0
                    } else {
                        1
                    }
                };
                previous_height = height;
                if img_y >= 0 && d2 < radius * radius && (!dither_black || (img_x + img_y) & 1 != 0)
                {
                    changes.push((img_x, img_y, best << 2 | brightness));
                }
            }
            for (x, y, c) in changes.drain(..) {
                consecutive |= self.update_color(x, y, c);
            }
        }
    }

    /// The `data` compound of `maps/<id>.dat`; the CODEC save arm omits
    /// optional defaults.
    pub fn to_nbt(&self) -> Tag {
        let mut data = vec![
            ("dimension", Tag::String(self.dimension.as_str().into())),
            ("xCenter", Tag::Int(self.center[0])),
            ("zCenter", Tag::Int(self.center[1])),
            ("colors", Tag::ByteArray(self.colors.clone())),
        ];
        if self.scale != 0 {
            data.push(("scale", Tag::Byte(self.scale as i8)));
        }
        for (key, value, default) in [
            ("locked", self.locked, false),
            ("trackingPosition", self.tracking, true),
            ("unlimitedTracking", self.unlimited, false),
        ] {
            if value != default {
                data.push((key, Tag::Byte(i8::from(value))));
            }
        }
        if !self.banners.is_empty() {
            data.push((
                "banners",
                Tag::List(self.banners.iter().map(MapBanner::to_nbt).collect()),
            ));
        }
        if !self.frames.is_empty() {
            data.push((
                "frames",
                Tag::List(self.frames.iter().copied().map(MapFrame::to_nbt).collect()),
            ));
        }
        Tag::compound(data)
    }

    /// Read the `data` compound of `maps/<id>.dat`.
    pub fn from_nbt(d: &Tag) -> Option<Self> {
        let int = |k: &str| match d.get(k) {
            Some(Tag::Int(v)) => Some(*v),
            Some(Tag::Byte(v)) => Some(i32::from(*v)),
            _ => None,
        };
        let dimension =
            text(d.get("dimension")).unwrap_or_else(|| "minecraft:overworld".to_owned());
        let mut colors = match d.get("colors") {
            Some(Tag::ByteArray(c)) => c.clone(),
            _ => Vec::new(),
        };
        colors.resize(128 * 128, 0);
        let list = |k: &str| match d.get(k) {
            Some(Tag::List(l)) => l.clone(),
            _ => Vec::new(),
        };
        let mut map = Self {
            center: [int("xCenter")?, int("zCenter")?],
            scale: int("scale").unwrap_or(0).clamp(0, 4) as u8,
            dimension,
            locked: int("locked").unwrap_or(0) != 0,
            tracking: int("trackingPosition").unwrap_or(1) != 0,
            unlimited: int("unlimitedTracking").unwrap_or(0) != 0,
            colors,
            decorations: Vec::new(),
            banners: list("banners")
                .iter()
                .filter_map(MapBanner::from_nbt)
                .collect(),
            frames: list("frames")
                .iter()
                .filter_map(MapFrame::from_nbt)
                .collect(),
            holders: Vec::new(),
            dirty: false,
        };
        // The constructor adds each marker without a level: no Nether spin.
        for b in map.banners.clone() {
            let (x, z) = (f64::from(b.pos[0]), f64::from(b.pos[2]));
            map.add_decoration(
                b.sprite(),
                None,
                DecorationKey::Banner(b.pos),
                x,
                z,
                180.0,
                b.name,
            );
        }
        for f in map.frames.clone() {
            let (x, z) = (f64::from(f.pos[0]), f64::from(f.pos[2]));
            let rotation = f64::from(f.rotation);
            map.add_decoration(
                FRAME,
                None,
                DecorationKey::Frame(f.entity_id),
                x,
                z,
                rotation,
                None,
            );
        }
        Some(map)
    }
}

/// One column of `MapItem.update`: the map colour of the highest coloured
/// block at or below the world surface, that block's y, and the fluid depth
/// above the first non-fluid block below it.
fn column_sample(
    behaviours: &Behaviours,
    level: &dyn LevelAccess,
    x: i32,
    z: i32,
) -> (u8, i32, i32) {
    let min_y = level.min_y();
    let mut y = level.world_surface(x, z);
    if y <= min_y {
        return (11, y, 0);
    }
    let mut color;
    loop {
        y -= 1;
        color = behaviours
            .facts(level.block_state(BlockPos::new(x, y, z)))
            .map_color;
        if color != 0 || y <= min_y {
            break;
        }
    }
    let state = level.block_state(BlockPos::new(x, y, z));
    let facts = behaviours.facts(state);
    let mut water_depth = 0;
    if y > min_y && facts.fluid.kind().template() != FluidTemplate::Empty {
        let mut solid = y - 1;
        loop {
            let below = behaviours.facts(level.block_state(BlockPos::new(x, solid, z)));
            solid -= 1;
            water_depth += 1;
            if solid <= min_y || below.fluid.kind().template() == FluidTemplate::Empty {
                break;
            }
        }
        // getCorrectStateForFluidBlock: the fluid unless sturdy on top.
        if !behaviours.is_face_sturdy(state, Direction::Up) {
            color = if facts.fluid.kind().template() == FluidTemplate::Lava {
                4
            } else {
                12
            };
        }
    }
    (color, y, water_depth)
}

fn clamp_map_coordinate(d: f32) -> i8 {
    if d <= -63.0 {
        -128
    } else if d >= 63.0 {
        127
    } else {
        (d * 2.0 + 0.5) as i8
    }
}

/// `MapItemSavedData.calculateRotation`: spinning in the Nether.
fn decoration_rotation(nether: bool, game_time: i64, y_rot: f64) -> u8 {
    if nether {
        let s = (game_time / 10) as i32;
        (s.wrapping_mul(s)
            .wrapping_mul(34_187_121)
            .wrapping_add(s.wrapping_mul(121))
            >> 15
            & 15) as u8
    } else {
        let adjusted = if y_rot < 0.0 {
            y_rot - 8.0
        } else {
            y_rot + 8.0
        };
        ((adjusted * 16.0 / 360.0) as i32 & 15) as u8
    }
}

/// The maps a world has loaded, and the highest id handed out
/// (`maps/last_id.dat`), loaded on first use.
#[derive(Default)]
pub struct MapStore {
    pub data: HashMap<i32, MapData>,
    last_id: Option<i32>,
    missing: HashSet<i32>,
}

impl MapStore {
    /// The map `id`, from the cache or its saved file; None when the world
    /// has no such map.
    pub fn get_or_load(
        &mut self,
        saved: &WorldSavedData,
        id: i32,
    ) -> io::Result<Option<&mut MapData>> {
        if !self.data.contains_key(&id) && !self.missing.contains(&id) {
            match saved.load_map_data(id)? {
                Some(tag) => match MapData::from_nbt(&tag) {
                    Some(map) => {
                        self.data.insert(id, map);
                    }
                    None => {
                        self.missing.insert(id);
                    }
                },
                None => {
                    self.missing.insert(id);
                }
            }
        }
        Ok(self.data.get_mut(&id))
    }

    fn last_id(&mut self, saved: &WorldSavedData) -> io::Result<i32> {
        if self.last_id.is_none() {
            self.last_id = Some(saved.load_last_map_id()?.unwrap_or(-1));
        }
        Ok(self.last_id.expect("just loaded"))
    }

    /// `MapIndex.getNextMapId`: the next free id, taken.
    pub fn next_map_id(&mut self, saved: &WorldSavedData) -> io::Result<i32> {
        let id = self.last_id(saved)? + 1;
        self.last_id = Some(id);
        Ok(id)
    }

    /// The id the next new map gets, without taking it.
    pub fn peek_map_id(&mut self, saved: &WorldSavedData) -> io::Result<i32> {
        Ok(self.last_id(saved)? + 1)
    }

    /// Register `map` under a new id and save it and the id counter at
    /// once, so a crash cannot hand the id out again.
    pub fn create(&mut self, saved: &WorldSavedData, mut map: MapData) -> io::Result<i32> {
        let id = self.next_map_id(saved)?;
        saved.save_map_data(id, map.to_nbt())?;
        map.mark_saved();
        saved.save_last_map_id(id)?;
        self.missing.remove(&id);
        self.data.insert(id, map);
        Ok(id)
    }

    /// `MapItem.getSavedData` as a menu reads it: whether map `id` is
    /// locked, and its scale; None when the world has no such map.
    pub fn state(&mut self, saved: &WorldSavedData, id: i32) -> io::Result<Option<(bool, u8)>> {
        Ok(self
            .get_or_load(saved, id)?
            .map(|map| (map.locked, map.scale)))
    }

    /// `MapItem.scaleMap` (`scale`) or `lockMap`: register the scaled or
    /// locked copy of map `id` under a new id (saved at once, like
    /// `create`); None without the source map.
    pub fn derive(
        &mut self,
        saved: &WorldSavedData,
        id: i32,
        scale: bool,
    ) -> io::Result<Option<i32>> {
        let copy = match self.get_or_load(saved, id)? {
            Some(map) if scale => map.scaled(),
            Some(map) => map.locked_copy(),
            None => return Ok(None),
        };
        Ok(Some(self.create(saved, copy)?))
    }

    /// Write changed maps and the id counter.
    pub fn save_dirty(&mut self, saved: &WorldSavedData) -> io::Result<()> {
        for (id, map) in &mut self.data {
            if map.is_dirty() {
                saved.save_map_data(*id, map.to_nbt())?;
                map.mark_saved();
            }
        }
        if let Some(last) = self.last_id {
            saved.save_last_map_id(last)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::level::data::map_color_id;

    #[test]
    fn map_color_col_converts_to_id() {
        assert_eq!(map_color_id(0), 0);
        // Grass (1), water (12), lava/fire (4) by their MapColor.col.
        assert_eq!(map_color_id(8368696), 1);
        assert_eq!(map_color_id(4210943), 12);
        assert_eq!(map_color_id(16711680), 4);
        assert_eq!(map_color_id(0x123456), 0);
    }

    #[test]
    fn fresh_centres_on_the_scale_cell() {
        let map = MapData::fresh(10.5, -70.2, 0, "minecraft:overworld");
        assert_eq!(map.center, [0, -128]);
        assert_eq!(map.scale, 0);
        assert!(map.tracking && !map.locked && !map.unlimited);
        assert_eq!(map.colors.len(), 128 * 128);
        let zoomed = MapData::fresh(10.5, -70.2, 2, "minecraft:overworld");
        assert_eq!(zoomed.center, [192, -320]);
    }

    #[test]
    fn nbt_roundtrip_keeps_fields_and_markers() {
        let mut map = MapData::fresh(200.0, 200.0, 1, "minecraft:the_nether");
        map.locked = true;
        map.tracking = false;
        map.unlimited = true;
        map.colors[5] = 42;
        map.banners.push(MapBanner {
            pos: [192, 64, 192],
            color: "red".to_owned(),
            name: Some("base".to_owned()),
        });
        map.frames.push(MapFrame {
            pos: [193, 64, 192],
            rotation: 90,
            entity_id: 7,
        });
        let back = MapData::from_nbt(&map.to_nbt()).expect("roundtrip");
        assert_eq!(back.center, map.center);
        assert_eq!(back.scale, 1);
        assert_eq!(back.dimension, "minecraft:the_nether");
        assert!(back.locked && !back.tracking && back.unlimited);
        assert_eq!(back.colors[5], 42);
        assert_eq!(back.banners, map.banners);
        assert_eq!(back.frames, map.frames);
        // The constructor re-adds the banner/frame markers.
        assert_eq!(back.decorations.len(), 2);
        assert!(!back.is_dirty());
    }

    #[test]
    fn update_packet_carries_patch_then_decorations_on_cadence() {
        let mut map = MapData::fresh(0.0, 0.0, 0, "minecraft:overworld");
        map.tick_carried_by(9, 100, [0.5, 0.5], 0.0, "minecraft:overworld", false);
        assert!(map.update_color(64, 64, 1 << 2 | 1));
        assert!(!map.update_color(64, 64, 1 << 2 | 1));
        let kind = |name: &str| (name == "player").then_some(0);
        let update = map.update_packet(3, 9, kind).expect("first packet");
        assert_eq!(update.map_id, 3);
        let patch = update.patch.expect("full patch first");
        assert_eq!((patch.width, patch.height), (128, 128));
        assert_eq!(patch.colors[64 + 64 * 128], 1 << 2 | 1);
        let decorations = update.decorations.expect("decorations first");
        assert_eq!(decorations.len(), 1);
        assert_eq!(decorations[0].kind, 0);
        // Nothing changed: no packet.
        assert!(map.update_packet(3, 9, kind).is_none());
        // A later pixel goes out as its own small patch.
        map.tick_carried_by(9, 101, [1.5, 0.5], 90.0, "minecraft:overworld", false);
        assert!(map.update_color(65, 64, 12 << 2 | 2));
        let update = map.update_packet(3, 9, kind).expect("patch packet");
        let patch = update.patch.expect("patch");
        assert_eq!(
            (patch.start_x, patch.start_y, patch.width, patch.height),
            (65, 64, 1, 1)
        );
    }

    #[test]
    fn store_creates_ids_and_persists_maps() {
        let root = std::env::temp_dir().join(format!("borizon-maps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let saved = WorldSavedData::new(&root);
        let mut store = MapStore::default();
        assert_eq!(store.peek_map_id(&saved).expect("peek"), 0);
        let first = store
            .create(&saved, MapData::fresh(0.0, 0.0, 0, "minecraft:overworld"))
            .expect("create first");
        assert_eq!(first, 0);
        assert!(root.join("data/minecraft/maps/0.dat").exists());
        assert!(root.join("data/minecraft/maps/last_id.dat").exists());
        // A fresh store resumes after the saved counter and reloads the map.
        let mut reopened = MapStore::default();
        assert_eq!(reopened.peek_map_id(&saved).expect("peek"), 1);
        let map = reopened
            .get_or_load(&saved, 0)
            .expect("load")
            .expect("map 0 exists");
        assert_eq!(map.center, [0, 0]);
        assert!(reopened.get_or_load(&saved, 99).expect("load").is_none());
        let second = reopened
            .create(&saved, MapData::fresh(500.0, 0.0, 0, "minecraft:overworld"))
            .expect("create second");
        assert_eq!(second, 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn scaled_and_locked_copies_follow_the_reference() {
        let mut map = MapData::fresh(4.5, 4.5, 0, "minecraft:overworld");
        assert_eq!(map.center, [0, 0]);
        map.tracking = false;
        map.unlimited = true;
        map.colors[5] = 42;
        map.banners.push(MapBanner {
            pos: [1, 64, 2],
            color: "red".to_owned(),
            name: None,
        });
        map.frames.push(MapFrame {
            pos: [3, 64, 4],
            rotation: 90,
            entity_id: 7,
        });
        map.decorations.push(Decoration {
            sprite: "map/decorations/red_x",
            x: 10,
            y: -10,
            rot: 0,
            name: None,
            key: DecorationKey::Banner([1, 64, 2]),
        });

        // Zoom out: one scale up, re-centred on the coarser cell, blank,
        // tracking flags kept, not locked.
        let scaled = map.scaled();
        assert_eq!((scaled.scale, scaled.center), (1, [64, 64]));
        assert!(scaled.colors.iter().all(|c| *c == 0));
        assert!(!scaled.tracking && scaled.unlimited && !scaled.locked);
        assert!(scaled.banners.is_empty() && scaled.decorations.is_empty());
        // Scale caps at 4.
        assert_eq!(
            MapData::fresh(0.0, 0.0, 4, "minecraft:overworld")
                .scaled()
                .scale,
            4
        );

        // Lock: same centre/scale/pixels/banners/decorations, locked,
        // frame markers not copied.
        let locked = map.locked_copy();
        assert_eq!((locked.scale, locked.center), (0, [0, 0]));
        assert_eq!(locked.colors[5], 42);
        assert_eq!(locked.banners, map.banners);
        assert_eq!(locked.decorations, map.decorations);
        assert!(locked.frames.is_empty());
        assert!(locked.locked && !locked.tracking && locked.unlimited);
    }

    #[test]
    fn store_derives_scaled_and_locked_copies_under_new_ids() {
        let root = std::env::temp_dir().join(format!("borizon-maps-derive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let saved = WorldSavedData::new(&root);
        let mut store = MapStore::default();
        let source = store
            .create(&saved, MapData::fresh(4.5, 4.5, 0, "minecraft:overworld"))
            .expect("create source");
        assert_eq!(
            store.state(&saved, source).expect("state"),
            Some((false, 0))
        );
        assert_eq!(store.state(&saved, 99).expect("state"), None);
        assert_eq!(store.derive(&saved, 99, true).expect("derive"), None);

        let scaled = store
            .derive(&saved, source, true)
            .expect("derive scaled")
            .expect("scaled id");
        assert_eq!(scaled, source + 1);
        assert!(
            root.join(format!("data/minecraft/maps/{scaled}.dat"))
                .exists()
        );
        assert_eq!(
            store.state(&saved, scaled).expect("state"),
            Some((false, 1))
        );
        // The source is untouched.
        assert_eq!(
            store.state(&saved, source).expect("state"),
            Some((false, 0))
        );

        let locked = store
            .derive(&saved, source, false)
            .expect("derive locked")
            .expect("locked id");
        assert_eq!(locked, scaled + 1);
        assert_eq!(store.state(&saved, locked).expect("state"), Some((true, 0)));
        // A fresh store reloads the copies and resumes after them.
        let mut reopened = MapStore::default();
        assert_eq!(
            reopened.state(&saved, locked).expect("state"),
            Some((true, 0))
        );
        assert_eq!(reopened.peek_map_id(&saved).expect("peek"), locked + 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn player_marker_turns_off_map_then_gone() {
        let mut map = MapData::fresh(0.0, 0.0, 0, "minecraft:overworld");
        map.tick_carried_by(1, 0, [200.0, 0.0], 0.0, "minecraft:overworld", false);
        assert_eq!(map.decorations[0].sprite, PLAYER_OFF_MAP);
        map.tick_carried_by(1, 1, [500.0, 0.0], 0.0, "minecraft:overworld", false);
        assert!(map.decorations.is_empty());
        map.unlimited = true;
        map.tick_carried_by(1, 2, [500.0, 0.0], 0.0, "minecraft:overworld", false);
        assert_eq!(map.decorations[0].sprite, PLAYER_OFF_LIMITS);
        // Another dimension: no marker.
        map.tick_carried_by(1, 3, [0.0, 0.0], 0.0, "minecraft:the_nether", false);
        assert!(map.decorations.is_empty());
    }
}
