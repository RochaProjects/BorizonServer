//! Filled maps (`MapItemSavedData`): the saved picture, its decorations and
//! holders, the render while held (`MapItem.update`) and the per-holder
//! update packet. Persistence is `data/minecraft/maps/<id>.dat` plus
//! `maps/last_id.dat`, through [`WorldSavedData`].
//!
//! Ported from the reference line's integrated-game maps; banner markers
//! toggle and are checked here, frame markers are placed and removed as a
//! map hangs in an item frame, cartography scale/lock copies and the
//! exploration biome preview are made here.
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecorationKey {
    Player(u32),
    Banner([i32; 3]),
    Frame(i32),
    /// A named entry of an item's `minecraft:map_decorations` (the
    /// exploration map's target is filed under `"+"`).
    Item(String),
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

/// `MapDecorationType.trackCount`: the decoration counts towards a map's
/// tracked limit.
fn tracks_count(sprite: &str) -> bool {
    decoration_type(sprite).is_some_and(|t| {
        t.starts_with("banner_")
            || matches!(
                t,
                "player"
                    | "frame"
                    | "red_marker"
                    | "blue_marker"
                    | "player_off_map"
                    | "player_off_limits"
            )
    })
}

/// A named `minecraft:map_decorations` entry: key, sprite, x, z, rotation.
#[derive(Clone, Debug, PartialEq)]
pub struct StaticDecoration {
    pub key: String,
    pub sprite: &'static str,
    pub x: f64,
    pub z: f64,
    pub rotation: f32,
}

/// `minecraft:map_decorations` of a map item, in the component's order.
pub fn static_decorations(tag: &Tag) -> Vec<StaticDecoration> {
    let Tag::Compound(entries) = tag else {
        return Vec::new();
    };
    let number = |t: Option<&Tag>| match t {
        Some(Tag::Double(b)) => Some(f64::from_bits(*b)),
        Some(Tag::Float(b)) => Some(f64::from(f32::from_bits(*b))),
        Some(Tag::Int(v)) => Some(f64::from(*v)),
        _ => None,
    };
    entries
        .iter()
        .filter_map(|(key, e)| {
            let sprite = match e.get("type") {
                Some(Tag::String(s)) => decoration_sprite(&s.to_string_lossy())?,
                _ => return None,
            };
            Some(StaticDecoration {
                key: key.to_string_lossy(),
                sprite,
                x: number(e.get("x"))?,
                z: number(e.get("z"))?,
                rotation: number(e.get("rotation")).unwrap_or(0.0) as f32,
            })
        })
        .collect()
}

/// `MapItemSavedData.addTargetDecoration`: the `"+"` entry of
/// `minecraft:map_decorations`, rotation 180.
pub fn target_decoration(decoration: &str, at: [i32; 3]) -> Tag {
    Tag::compound([(
        "+",
        Tag::compound([
            ("type", Tag::String(decoration.into())),
            ("x", Tag::Double(f64::from(at[0]).to_bits())),
            ("z", Tag::Double(f64::from(at[2]).to_bits())),
            ("rotation", Tag::Float(180.0f32.to_bits())),
        ]),
    )])
}

/// A player carrying a map (`MapItemSavedData.HoldingPlayer`): the column
/// sweep's step, and what changed since the last update packet it was sent.
struct Holder {
    who: u32,
    /// The last tick it carried the map.
    carried: i64,
    /// The last tick it saw the map framed (frames tick every 10).
    framed: i64,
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
            framed: 0,
            step: 0,
            dirty: Some([0, 0, 127, 127]),
            decorations: true,
            tick: 0,
            invisible: false,
        }
    }
    /// Still carrying the map, or seeing it framed (frames tick every 10).
    fn holds(&self, now: i64) -> bool {
        self.carried + 1 >= now || self.framed + 10 >= now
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
        self.holders.retain(|h| h.holds(now));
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
        self.hide_invisible(who);
    }

    /// `tickCarriedBy`'s check on every holder but `who`, the player
    /// ticking: one wearing map invisibility gear has no marker.
    fn hide_invisible(&mut self, who: u32) {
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

    /// `MapItemSavedData.tickCarriedBy` with `placedInFrame`, for `who`, a
    /// player in the level of the item frame holding the map at block
    /// `frame_pos`, facing `facing` (`Direction.get3DDataValue`), entity
    /// `frame_id`. `carries` is whether their inventory holds the map
    /// (`mapMatcher`), `invisible` whether they wear map invisibility gear.
    /// Without a carried copy the player has no marker; the frame gets its
    /// own, which replaces the marker of another frame entity remembered at
    /// the same block.
    pub fn tick_framed(
        &mut self,
        who: u32,
        now: i64,
        carries: bool,
        invisible: bool,
        frame_pos: [i32; 3],
        facing: u8,
        frame_id: i32,
    ) {
        let h = self.holder(who);
        h.framed = now;
        h.invisible = invisible;
        if !carries {
            self.remove_decoration(DecorationKey::Player(who));
        }
        self.hide_invisible(who);
        if !self.tracking {
            return;
        }
        if let Some(old) = self.frames.iter().find(|f| f.pos == frame_pos).copied()
            && old.entity_id != frame_id
        {
            self.remove_decoration(DecorationKey::Frame(old.entity_id));
        }
        // Direction.get2DDataValue (south 0, west 1, north 2, east 3, -1
        // for up/down) times 90.
        let rotation = match facing {
            3 => 0,
            4 => 90,
            2 => 180,
            5 => 270,
            _ => -90,
        };
        let (x, z) = (f64::from(frame_pos[0]), f64::from(frame_pos[2]));
        self.add_decoration(
            FRAME,
            Some(now),
            DecorationKey::Frame(frame_id),
            x,
            z,
            f64::from(rotation),
            None,
        );
        let marker = MapFrame {
            pos: frame_pos,
            rotation,
            entity_id: frame_id,
        };
        match self.frames.iter().position(|f| f.pos == frame_pos) {
            Some(i) if self.frames[i] == marker => {}
            Some(i) => {
                self.frames[i] = marker;
                self.dirty = true;
            }
            None => {
                self.frames.push(marker);
                self.dirty = true;
            }
        }
    }

    /// `MapItemSavedData.removedFromFrame`: the frame entity's marker goes,
    /// and the frame remembered at its block.
    pub fn removed_from_frame(&mut self, pos: [i32; 3], entity_id: i32) {
        self.remove_decoration(DecorationKey::Frame(entity_id));
        self.frames.retain(|f| f.pos != pos);
        self.dirty = true;
    }

    /// `tickCarriedBy` adds only missing component keys. Another carried
    /// copy without those entries must not erase an explorer map's target.
    pub fn add_item_decorations(&mut self, targets: &[StaticDecoration], game_time: i64) {
        for target in targets {
            let key = DecorationKey::Item(target.key.clone());
            if !self.decorations.iter().any(|d| d.key == key) {
                self.add_decoration(
                    target.sprite,
                    Some(game_time),
                    key,
                    target.x,
                    target.z,
                    f64::from(target.rotation),
                    None,
                );
            }
        }
    }

    /// `MapItemSavedData.isTrackedCountOverLimit`: more than `limit`
    /// decorations count (`MapDecorationType.trackCount`).
    pub fn tracked_over_limit(&self, limit: usize) -> bool {
        self.decorations
            .iter()
            .filter(|d| tracks_count(d.sprite))
            .count()
            > limit
    }

    /// `MapItemSavedData.toggleBanner`: a banner inside the map that has no
    /// marker gets one (unless the map tracks too many), one whose marker is
    /// there as it stands loses it, and a changed banner's marker is renewed.
    /// `current` is the banner at `pos` (`MapBanner.fromWorld`); true when
    /// the markers changed.
    pub fn toggle_banner(
        &mut self,
        pos: [i32; 3],
        current: Option<MapBanner>,
        game_time: i64,
    ) -> bool {
        let (x_pos, z_pos) = (f64::from(pos[0]) + 0.5, f64::from(pos[2]) + 0.5);
        let scale = f64::from(1 << self.scale);
        let xd = (x_pos - f64::from(self.center[0])) / scale;
        let yd = (z_pos - f64::from(self.center[1])) / scale;
        if !(xd >= -63.0 && yd >= -63.0 && xd <= 63.0 && yd <= 63.0) {
            return false;
        }
        let Some(banner) = current else {
            return false;
        };
        if let Some(i) = self.banners.iter().position(|b| *b == banner) {
            self.banners.remove(i);
            self.remove_decoration(DecorationKey::Banner(pos));
            self.dirty = true;
            return true;
        }
        if self.tracked_over_limit(256) {
            return false;
        }
        self.banners.retain(|b| b.pos != pos);
        self.banners.push(banner.clone());
        let sprite = banner.sprite();
        self.add_decoration(
            sprite,
            Some(game_time),
            DecorationKey::Banner(pos),
            x_pos,
            z_pos,
            180.0,
            banner.name,
        );
        self.dirty = true;
        true
    }

    /// `MapItemSavedData.checkBanners`: a banner marker in the column `x`,
    /// `z` whose banner is gone or changed (`current` reads
    /// `MapBanner.fromWorld` at a position) is dropped with its decoration.
    pub fn check_banners(
        &mut self,
        x: i32,
        z: i32,
        current: impl Fn([i32; 3]) -> Option<MapBanner>,
    ) {
        let stale: Vec<MapBanner> = self
            .banners
            .iter()
            .filter(|b| b.pos[0] == x && b.pos[2] == z && current(b.pos).as_ref() != Some(*b))
            .cloned()
            .collect();
        for banner in stale {
            self.banners.retain(|b| *b != banner);
            self.remove_decoration(DecorationKey::Banner(banner.pos));
            self.dirty = true;
        }
    }

    /// `MapItem.renderBiomePreviewMap`: water outlines
    /// (`#water_on_map_outlines`) drawn in orange and brown over the map's
    /// biomes at sea level. `watery` is the 128x128 row-major grid of
    /// whether each pixel's biome is in that tag.
    pub fn render_biome_preview(&mut self, watery: &[bool]) {
        if watery.len() != 128 * 128 {
            return;
        }
        let is_watery = |x: i32, z: i32| watery[(z * 128 + x) as usize];
        // MapColor ids and MapColor.Brightness ids.
        const ORANGE: u8 = 15;
        const BROWN: u8 = 26;
        const LOW: u8 = 0;
        const NORMAL: u8 = 1;
        const HIGH: u8 = 2;
        const LOWEST: u8 = 3;
        for mx in 1..127 {
            for mz in 1..127 {
                let mut water_count = 0;
                for dx in -1..2 {
                    for dz in -1..2 {
                        if (dx != 0 || dz != 0) && is_watery(mx + dx, mz + dz) {
                            water_count += 1;
                        }
                    }
                }
                let mut brightness = LOWEST;
                let mut color = 0;
                if is_watery(mx, mz) {
                    color = ORANGE;
                    if water_count > 7 && mz % 2 == 0 {
                        let sin = horizon_core::geometry::trig::sin(f64::from(mz as f32 + 0.0));
                        match (mx + (sin * 7.0) as i32) / 8 % 5 {
                            0 | 4 => brightness = LOW,
                            1 | 3 => brightness = NORMAL,
                            2 => brightness = HIGH,
                            _ => {}
                        }
                    } else if water_count > 7 {
                        color = 0;
                    } else if water_count > 5 {
                        brightness = NORMAL;
                    } else if water_count > 1 {
                        brightness = LOW;
                    }
                } else if water_count > 0 {
                    color = BROWN;
                    brightness = if water_count > 3 { NORMAL } else { LOWEST };
                }
                if color != 0 {
                    self.update_color(mx, mz, color << 2 | brightness);
                }
            }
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
    fn banner_marker_toggles_renews_and_checks() {
        let mut map = MapData::fresh(0.5, 0.5, 0, "minecraft:overworld");
        let banner = MapBanner {
            pos: [2, 64, -3],
            color: "red".to_owned(),
            name: Some("{\"text\":\"Base\"}".to_owned()),
        };
        // Outside the map, or no banner there: no toggle.
        assert!(!map.toggle_banner([200, 64, 0], Some(banner.clone()), 0));
        assert!(!map.toggle_banner(banner.pos, None, 0));
        // First use marks it: banner saved, decoration at the block centre
        // with the banner's colour sprite and name, rotation 180.
        assert!(map.toggle_banner(banner.pos, Some(banner.clone()), 0));
        assert_eq!(map.banners, [banner.clone()]);
        assert_eq!(map.decorations.len(), 1);
        let d = &map.decorations[0];
        assert_eq!(d.sprite, "map/decorations/red_banner");
        assert_eq!((d.x, d.y), (5, -4));
        assert_eq!(d.name, banner.name);
        assert_eq!(d.key, DecorationKey::Banner(banner.pos));
        // The marker survives a save/load round trip.
        let back = MapData::from_nbt(&map.to_nbt()).expect("reload");
        assert_eq!(back.banners, map.banners);
        assert_eq!(back.decorations.len(), 1);
        // A changed banner (renamed) renews the marker instead of removing.
        let renamed = MapBanner {
            name: None,
            ..banner.clone()
        };
        assert!(map.toggle_banner(banner.pos, Some(renamed.clone()), 0));
        assert_eq!(map.banners, [renamed.clone()]);
        assert_eq!(map.decorations[0].name, None);
        // Using it again as it stands removes marker and decoration.
        assert!(map.toggle_banner(banner.pos, Some(renamed.clone()), 0));
        assert!(map.banners.is_empty() && map.decorations.is_empty());
        // checkBanners drops a marker whose banner is gone or changed, and
        // leaves other columns alone.
        assert!(map.toggle_banner(banner.pos, Some(banner.clone()), 0));
        map.check_banners(9, 9, |_| None);
        assert_eq!(map.banners.len(), 1);
        map.check_banners(banner.pos[0], banner.pos[2], |_| Some(banner.clone()));
        assert_eq!(map.banners.len(), 1);
        map.check_banners(banner.pos[0], banner.pos[2], |_| None);
        assert!(map.banners.is_empty() && map.decorations.is_empty());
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

    #[test]
    fn map_invisibility_gear_hides_marker_from_other_holders() {
        let mut map = MapData::fresh(0.0, 0.0, 0, "minecraft:overworld");
        // Holder 1 wears map invisibility gear; their own tick still
        // marks them, but holder 2's tick hides the marker.
        map.tick_carried_by(1, 0, [0.0, 0.0], 0.0, "minecraft:overworld", true);
        assert_eq!(map.decorations.len(), 1);
        map.tick_carried_by(2, 1, [10.0, 0.0], 0.0, "minecraft:overworld", false);
        assert_eq!(map.decorations.len(), 1);
        assert_eq!(map.decorations[0].key, DecorationKey::Player(2));
        // Taking the gear off brings the marker back on the next ticks.
        map.tick_carried_by(1, 2, [0.0, 0.0], 0.0, "minecraft:overworld", false);
        map.tick_carried_by(2, 3, [10.0, 0.0], 0.0, "minecraft:overworld", false);
        assert_eq!(map.decorations.len(), 2);
    }

    #[test]
    fn biome_preview_paints_water_outlines() {
        let mut map = MapData::fresh(0.0, 0.0, 2, "minecraft:overworld");
        // Left half water, right half land: the shoreline column of land
        // is brown, the water edge is orange, deep water on odd rows is
        // left blank and far land stays blank.
        let watery: Vec<bool> = (0..128).flat_map(|_| (0..128).map(|x| x < 64)).collect();
        map.render_biome_preview(&watery);
        let at = |x: usize, z: usize| map.colors[x + z * 128];
        assert_eq!(at(63, 64) >> 2, 15, "water edge is orange");
        assert_eq!(at(64, 64) >> 2, 26, "shoreline land is brown");
        assert_eq!(at(10, 65), 0, "deep water on an odd row is blank");
        assert_ne!(at(10, 64), 0, "deep water on an even row is patterned");
        assert_eq!(at(120, 64), 0, "far land stays blank");
        assert_eq!(at(0, 64), 0, "the border row/column is not painted");
    }

    #[test]
    fn target_decoration_reads_back_and_marks_the_map() {
        let tag = target_decoration("minecraft:red_x", [120, 40, -300]);
        let targets = static_decorations(&tag);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].key, "+");
        assert_eq!(targets[0].sprite, "map/decorations/red_x");
        assert_eq!(
            (targets[0].x, targets[0].z, targets[0].rotation),
            (120.0, -300.0, 180.0)
        );
        // Centred on the target at zoom 2, the marker sits mid-map with
        // the vanilla rotation for 180 degrees; adding it again (another
        // carried copy) does not duplicate or move it.
        let mut map = MapData::fresh(120.0, -300.0, 2, "minecraft:overworld");
        map.unlimited = true;
        map.add_item_decorations(&targets, 0);
        map.add_item_decorations(&targets, 1);
        assert_eq!(map.decorations.len(), 1);
        let d = &map.decorations[0];
        assert_eq!(d.key, DecorationKey::Item("+".to_owned()));
        assert_eq!(d.rot, 8);
        // The fresh centre snaps to the scale-2 grid cell (192, -320),
        // so the target at (120, -300) marks at (-35, 10) half-pixels.
        assert_eq!((map.center, d.x, d.y), ([192, -320], -35, 10));
    }

    #[test]
    fn framed_map_marker_places_replaces_and_removes() {
        let mut map = MapData::fresh(0.0, 0.0, 0, "minecraft:overworld");
        // A viewer who does not carry the map: no player marker, the frame
        // (facing west, rotation 90) marks at its block.
        map.tick_framed(9, 100, false, false, [10, 64, -5], 4, 77);
        assert_eq!(map.decorations.len(), 1);
        let d = &map.decorations[0];
        assert_eq!(d.sprite, FRAME);
        assert_eq!(d.key, DecorationKey::Frame(77));
        assert_eq!((d.x, d.y, d.rot), (20, -9, 4));
        assert_eq!(
            map.frames,
            vec![MapFrame {
                pos: [10, 64, -5],
                rotation: 90,
                entity_id: 77,
            }]
        );
        assert!(map.is_dirty());
        // The framed-only holder still gets the update packet, and keeps
        // getting them while the frame ticks every 10.
        let kind = |name: &str| (name == "frame").then_some(1);
        let update = map.update_packet(3, 9, kind).expect("framed packet");
        assert_eq!(update.decorations.expect("decorations")[0].kind, 1);
        // Another frame entity at the same block replaces the marker.
        map.tick_framed(9, 110, false, false, [10, 64, -5], 3, 78);
        assert_eq!(map.decorations.len(), 1);
        assert_eq!(map.decorations[0].key, DecorationKey::Frame(78));
        assert_eq!(map.frames[0].entity_id, 78);
        assert_eq!(map.frames[0].rotation, 0);
        // Taking the map out of the frame forgets the marker and the frame.
        map.removed_from_frame([10, 64, -5], 78);
        assert!(map.decorations.is_empty());
        assert!(map.frames.is_empty());
        // A floor frame (facing up) records rotation -90, like vanilla's
        // get2DDataValue of -1 times 90.
        map.tick_framed(9, 120, true, false, [0, 64, 0], 1, 79);
        assert_eq!(map.frames[0].rotation, -90);
        // No tracking, no frame marker (the holder still ticks).
        map.tracking = false;
        map.tick_framed(9, 130, false, false, [20, 64, 20], 3, 80);
        assert_eq!(map.frames.len(), 1);
    }
}
