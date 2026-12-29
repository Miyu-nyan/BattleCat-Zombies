//! Zombie co-op (server.ini [Matches] ZombieMode): in Team Deathmatch the players share one team and fight waves
//! of the Practice Zone's zombies. The match owns the zombies; every player's client is told the same spawns,
//! paths, health and deaths, encoded with that client's ID table.

use std::collections::{HashMap, HashSet};

use super::*;
use crate::build::Build;
use crate::game::gameplay::AcceptedShot;
use crate::wire::IdTable;
use crate::content::{RangeHitbox, Spawn};
use crate::game::npc::{MotionPlan, Npc};
use crate::game::{damage_feedback, events, navigation, practice_targets};
use crate::game::navigation::{Ledges, Leg};

/// The mode that zombies replace; all other modes play as usual.
const MODE: &str = "tdm";
const FIRST_WAVE: u32 = 20;
const WAVE_GROWTH: u32 = 10;
/// The original horde script never has more than this many alive; the rest of a wave follows as they die.
const MAX_ALIVE: usize = 30;
const HEALTH: f32 = 160.;
/// Each wave after the first adds this share of the first wave's health.
const HEALTH_GROWTH: f32 = 0.05;
/// In the first wave zombies start this much farther away.
const FIRST_SPAWN_DISTANCE: f32 = 25.;
const FIRST_SPAWN_REACH: f32 = 55.;
/// Every this many waves a boss comes, and the players get the next weapons.
const BOSS_WAVES: u32 = 5;
const WEAPON_WAVES: u32 = 4;
/// A boss has this many times a zombie's health for each player and walks at this pace. The first hits for the first
/// of `BOSS_DAMAGE`, the second for the second, every later one for the last.
const BOSS_DAMAGE: [f32; 3] = [35., 50., 75.];
/// Every this many waves the players' maximum health grows by `HEALTH_BONUS`.
const HEALTH_BONUS_WAVES: u32 = 10;
const HEALTH_BONUS: i32 = 30;
const BOSS_HEALTH: f32 = 10.;
const BOSS_PACE: f32 = 3.;
/// The chance in a hundred that a kill brings a power-up, and how long the timed ones last.
const POWER_UP_CHANCE: usize = 3;
const POWER_UP_MS: u64 = 15_000;
const REFILL_MS: u64 = 200;
/// The ranked (Defuse) preset loadouts by strength: pistols, SMGs and shotguns, rifles; then the LMG presets.
const WEAPON_TIERS: [&[&str]; 4] = [
    &["E514ACF966D691000004AA883EB898BE", "E514ACF966D66C83000DC52276F134A9", "E514ACF966D66C82000DC51A00847793",
        "E514ACF966D690DE0004AA87EE5D5B2E"],
    &["E514ACF966D6962C0004AAA3B564155B", "E514ACF966D696D20004AAA94505C0D5", "E514ACF966D698CE0004AAAFAC878680",
        "E514ACF966D698FB0004AAB5EF3470E0", "E514ACF966D69A7E0004AABB5E19CD76"],
    &["E514ACF966D69BFF0004AADB8401792E", "E514ACF966D69BDA0004AAD32011A309", "E514ACF966D69C5A0004AAE1B8540028",
        "E514ACF966D69DAA0004AAF5D34356E1"],
    &["0557F87B668B891F00053C48EBE4FBEF", "0557F87B668B8BD500053C561411D0D2", "0557F87B668C9C8E000A57D9064545A2"],
];
/// Kills without dying that earn a speed boost, and how long it lasts.
const STREAK: u32 = 10;
const BOOST_MS: u64 = 10_000;
/// An invisible player this close is backed away from.
const RETREAT_RANGE: f32 = 14.;
const RETREAT_STEP: f32 = 6.;
const ZAP_RANGE: f32 = 2.5;
const ZAP_DAMAGE: f32 = 80.;
const ZAP_STUN_MS: u64 = 2000;
const ZAP_INTERVAL_MS: u64 = 1500;
/// Zombies stand in for enemy soldiers in the devices' target choice, under numbers no connection has.
const FIRST_TARGET: usize = usize::MAX / 2;
/// A zombie away from every player that has not got this far in this long is stuck, and spawns again elsewhere.
const STUCK_DISTANCE: f32 = 1.;
const STUCK_MS: u64 = 4000;
const MELEE_DAMAGE: f32 = 25.;
const MELEE_RANGE: f32 = 1.5;
const MELEE_SLACK: f32 = 0.5;
const MELEE_WINDUP_MS: u64 = 400;
const MELEE_INTERVAL_MS: u64 = 1200;
/// As the original horde: a path is renewed once the player has moved this far from its goal, and at the latest
/// after the limit. Renewing it more often restarts the walk animation.
const REPLAN_MS: u64 = 1000;
const REPLAN_SHIFT: f32 = 2.;
const REPLAN_LIMIT_MS: u64 = 3000;
/// A zombie is not steered until its creation reached the clients.
const SETTLE_MS: u64 = 300;
/// How far to the side of the shared way a zombie walks, at most.
const LANE: f32 = 1.4;
/// Where around its player a zombie heads, so that they close in from different sides.
const RING: f32 = 1.2;
const FIRST_WAVE_DELAY_MS: u64 = 10_000;
const WAVE_PAUSE_MS: u64 = 8000;
const DESPAWN_MS: u64 = 2500;
const SPAWN_DISTANCE: f32 = 12.;
/// Spawns prefer points no farther than this from the nearest player.
const SPAWN_REACH: f32 = 32.;
/// Random points tried for one that no player can see, near the players and again farther out.
const SPAWN_SAMPLES: usize = 16;
/// Each wave after the first adds this share of a zombie's first-wave speed.
const WAVE_SPEEDUP: f32 = 0.1;
/// The zombie match lasts this long, instead of Team Deathmatch's ten minutes.
pub(super) const MATCH_SECONDS: u64 = 60 * 60;
const FIRST_HANDLE: u64 = 0xC000_0000;
const SHOT_DEPTH: f32 = 0.6;
const HITBOXES: [RangeHitbox; 4] = [
    RangeHitbox { part: TargetPart::Head, center: [0., 1.47, 0.], size: [0.32, 0.32, 0.32], rotation: [0.; 3] },
    RangeHitbox { part: TargetPart::UpperBody, center: [0., 1.1, 0.], size: [0.5, 0.42, 0.36], rotation: [0.; 3] },
    RangeHitbox { part: TargetPart::MiddleBody, center: [0., 0.77, 0.], size: [0.42, 0.24, 0.32], rotation: [0.; 3] },
    RangeHitbox { part: TargetPart::Legs, center: [0., 0.33, 0.], size: [0.4, 0.66, 0.32], rotation: [0.; 3] },
];

struct Zombie {
    entity: Id,
    position: [f32; 3],
    heading: f32,
    health: f32,
    path: Vec<[f32; 3]>,
    goal: [f32; 3],
    born_at: u64,
    /// Where and when it last made headway.
    anchor: ([f32; 3], u64),
    /// Fixes this zombie's lane, side of the player, route preference and pace.
    seed: u32,
    plan_id: u64,
    moved_at: u64,
    planned_at: u64,
    next_bite_at: u64,
    bite: Option<(u64, usize)>,
    died_at: Option<u64>,
    dot: Option<Dot>,
    retreating: bool,
    /// Stunned or blinded until then: it neither walks nor bites.
    stunned_until: u64,
    boss: bool,
}

/// Fire or a shock wire that keeps hurting one zombie.
#[derive(Clone, Copy)]
struct Dot {
    conn: usize,
    weapon: Id,
    origin: [f32; 3],
    damage: f32,
    tick_ms: u64,
    until: u64,
    next: u64,
}

impl Zombie {
    /// In the first wave half shamble at 2 to 3 m/s, three in ten walk at 3 to 4, three in twenty hurry at 4 to 5 and
    /// one in twenty runs at 6. Every later wave is faster by `WAVE_SPEEDUP` of that.
    /// Dealt out, not rolled: every twenty consecutive zombies hold exactly this mix, so no wave is luckier.
    fn pace(&self, wave: u32) -> f32 {
        let faster = 1. + WAVE_SPEEDUP * wave.saturating_sub(1) as f32;
        if self.boss { return BOSS_PACE * faster; }
        let slot = self.seed % 20 * 7 % 20;
        let spread = |first: u32, count: u32| ((slot - first) as f32 + 0.5) / count as f32;
        let base = match slot {
            0 => 6.,
            1..4 => 4. + spread(1, 3),
            4..10 => 3. + spread(4, 6),
            _ => 2. + spread(10, 10),
        };
        base * faster
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum PowerUp { InstaKill, Nuke, EndlessMagazine }

pub(super) struct Zombies {
    template: Id,
    faction: Id,
    wave: u32,
    kills: u32,
    /// Per player: kills since their last death.
    /// When each owner's Spiderbot may shock again.
    zaps: HashMap<usize, u64>,
    streaks: HashMap<usize, u32>,
    /// Per boosted player, when the boost ends.
    boosts: HashMap<usize, u64>,
    /// Zombies of this wave that have yet to spawn.
    waiting: u32,
    next_wave_at: Option<u64>,
    serial: u32,
    alive: Vec<Zombie>,
    /// Players whose clients have been told about the living zombies.
    viewers: HashSet<usize>,
    random: u64,
    started: Instant,
    insta_kill_until: u64,
    endless_until: u64,
    next_refill: u64,
    /// While a nuke's kills are counted, which bring no power-ups.
    nuking: bool,
    /// `POWER_UP_CHANCE`; tests turn it off, so that no kill of theirs brings one by luck.
    power_up_chance: usize,
    /// A boss that has yet to spawn, with the health it has left.
    boss_due: Option<f32>,
    /// Players whose weapons could not be handed out, so that it is not tried every tick.
    unarmed: HashSet<usize>,
    /// Per player: the life and the health bonus their game was last told.
    fortified: HashMap<usize, (u64, i32)>,
}

fn wave_size(wave: u32) -> u32 { FIRST_WAVE + WAVE_GROWTH * (wave - 1) }

fn boss_damage(wave: u32) -> f32 {
    BOSS_DAMAGE[((wave / BOSS_WAVES).max(1) as usize - 1).min(BOSS_DAMAGE.len() - 1)]
}

/// The client's maximum-health attribute, which Lum Hunt's power-up raises.
fn health_attribute(build: &Build) -> Option<crate::content::HealthBonus> {
    build.matchmaking.modes.iter().find_map(|mode| Some(mode.rules.as_ref()?.hot_shot.as_ref()?.lums.as_ref()?.power_ups.as_ref()?.extra_health))
}

fn wave_health(wave: u32) -> f32 { HEALTH * (1. + HEALTH_GROWTH * wave.saturating_sub(1) as f32) }

/// The preset a player carries in this wave; players of one match differ where the tier has enough.
fn wave_loadout(wave: u32, conn: usize) -> Option<&'static crate::content::Loadout> {
    let tier = WEAPON_TIERS[(wave.saturating_sub(1) / WEAPON_WAVES).min(WEAPON_TIERS.len() as u32 - 1) as usize];
    crate::content::get().loadout(Id::from_guid(tier[conn % tier.len()]).ok()?)
}

fn flat(a: [f32; 3], b: [f32; 3]) -> f32 { (a[0] - b[0]).hypot(a[2] - b[2]) }

impl Zombies {
    /// None for every mode but Team Deathmatch, and for builds without zombie assets.
    pub(super) fn new(build: &Build, mode: &str) -> Option<Self> {
        let horde = build.practice.horde.as_ref().filter(|_| mode == MODE)?;
        let started = crate::game::time::now();
        let random = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos() as u64 | 1;
        Some(Self { template: horde.zombie, faction: horde.zombie_faction, wave: 0, kills: 0, zaps: HashMap::new(), streaks: HashMap::new(), boosts: HashMap::new(), waiting: 0, next_wave_at: None, serial: 0,
            alive: Vec::new(), viewers: HashSet::new(), random, started, insta_kill_until: 0, endless_until: 0, next_refill: 0,
            nuking: false, power_up_chance: POWER_UP_CHANCE, boss_due: None, unarmed: HashSet::new(), fortified: HashMap::new() })
    }

    fn roll(&mut self, below: usize) -> usize {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        (self.random % below.max(1) as u64) as usize
    }

    /// A random point of the map away from every player and that `hidden` accepts, preferably a near one. Where none
    /// is found, one out of reach or else any far one; the farthest of all if none is far enough.
    fn spawn_point(&mut self, points: &[[f32; 3]], players: &[(usize, [f32; 3])], hidden: impl Fn([f32; 3]) -> bool) -> Option<[f32; 3]> {
        let (min, reach) = if self.wave <= 1 { (FIRST_SPAWN_DISTANCE, FIRST_SPAWN_REACH) } else { (SPAWN_DISTANCE, SPAWN_REACH) };
        let nearest = |at: [f32; 3]| players.iter().map(|&(_, player)| flat(at, player)).fold(f32::INFINITY, f32::min);
        let far: Vec<[f32; 3]> = points.iter().copied().filter(|&at| nearest(at) >= min).collect();
        if far.is_empty() { return points.iter().copied().max_by(|a, b| nearest(*a).total_cmp(&nearest(*b))); }
        let (close, distant): (Vec<[f32; 3]>, Vec<[f32; 3]>) = far.iter().copied().partition(|&at| nearest(at) <= reach);
        for pool in [&close, &distant] {
            for _ in 0..SPAWN_SAMPLES.min(pool.len() * 4) {
                let at = pool[self.roll(pool.len())];
                if hidden(at) { return Some(at); }
            }
        }
        let pool = if distant.is_empty() { close } else { distant };
        let index = self.roll(pool.len());
        Some(pool[index])
    }
}

/// A value in 0..1 that stays the same for one zombie and one `salt`.
fn trait_of(seed: u32, salt: u32) -> f32 {
    let mut x = (seed.wrapping_add(1)).wrapping_mul(0x9E37_79B9) ^ salt.wrapping_mul(0x85EB_CA6B);
    x = (x ^ (x >> 16)).wrapping_mul(0x45D9_F3B);
    (x ^ (x >> 16)) as f32 / u32::MAX as f32
}

/// The place beside its player that this zombie heads for.
fn ring_goal(seed: u32, target: [f32; 3]) -> [f32; 3] {
    let angle = trait_of(seed, 1) * std::f32::consts::TAU;
    [target[0] + angle.sin() * RING, target[1], target[2] + angle.cos() * RING]
}

/// Moves a way's inner points into this zombie's lane. `walkable` returns the floor at a point, if there is any.
fn spread(seed: u32, from: [f32; 3], path: &mut [[f32; 3]], fixed: &[bool], walkable: impl Fn([f32; 3]) -> Option<[f32; 3]>) {
    let lane = (trait_of(seed, 2) * 2. - 1.) * LANE;
    let mut previous = from;
    for index in 0..path.len().saturating_sub(1) {
        let point = path[index];
        let next = path[index + 1];
        let (dx, dz) = (next[0] - previous[0], next[2] - previous[2]);
        let length = dx.hypot(dz);
        previous = point;
        // Ledge ends stay exact.
        if fixed[index] || length < 0.1 { continue; }
        let shifted = [point[0] + dz / length * lane, point[1], point[2] - dx / length * lane];
        if let Some(at) = walkable(shifted).filter(|at| (at[1] - point[1]).abs() < 0.6) { path[index] = at; }
    }
}

/// Whether a zombie standing on `at` has space over its head and in most directions.
fn has_room(collision: &crate::game::collision::Collision, at: [f32; 3]) -> bool {
    [0.5, 1.2].into_iter().all(|height| {
        let probes = collision.probes([at[0], at[1] + height, at[2]], 1.);
        probes[8] >= 0.8 && probes[..8].iter().filter(|&&free| free >= 0.7).count() >= 6
    })
}

/// The Hot Shot's `Adrenaline`: the client's own movement and reload bonus. Its strength is in the client's files.
fn adrenaline(build: &Build) -> Option<crate::content::SelfStatus> {
    build.matchmaking.modes.iter().find_map(|mode| Some(mode.rules.as_ref()?.hot_shot.as_ref()?.status))
}

fn creation(build: &Build, ids: &mut IdTable, template: Id, faction: Id, zombie: &Zombie, clock: i64) -> Vec<u8> {
    let mut frames = events::announce(build, ids, &[zombie.entity, template, faction]);
    frames.extend(Npc { entity: zombie.entity, template, spawn: Spawn { position: zombie.position, angle: zombie.heading },
        owner: Id::NULL, instance: Id::NULL }.create(build, ids));
    frames.extend(events::faction_snapshot(build, zombie.entity, faction, ids));
    frames.extend(events::health_snapshot(build, zombie.entity, clock, zombie.health.ceil() as i32, ids));
    frames
}

impl Instance {
    /// Turns this match into zombie co-op, if its mode is the one zombies replace.
    pub(super) fn start_zombies(&mut self, plan: crate::game::match_world::Plan) {
        let Some(build) = self.members.first().map(|seat| seat.member.build) else { return };
        let Some(zombies) = Zombies::new(build, &plan.mode.key) else { return };
        self.zombies = Some(zombies);
        // The map's reachable points and ledges, built on a background thread as for bots.
        self.roam = Some(crate::game::bots::LazyRoam::start(build, plan));
        if let Some(flow) = &mut self.match_flow { flow.set_match_length(std::time::Duration::from_secs(MATCH_SECONDS)); }
    }

    /// The status's effect (the movement bonus) is a script that starts a tick after its rule, as in Hot Shot.
    fn start_boost(&mut self, index: usize) {
        let member = &mut self.members[index].member;
        let Some(gameplay) = member.gameplay.as_mut() else { return };
        let Some(mut status) = gameplay.hot_shot.filter(|status| status.graph.is_none()) else { return };
        let frames = status.start_graph(member.build, LOCAL_PLAYER, gameplay.player.inventory.instance(), &mut member.ids);
        gameplay.hot_shot = Some(status);
        if !frames.is_empty() { self.members[index].send(("zombie-boost", frames), &self.log); }
    }

    /// Players whose game shows the match world.
    fn zombie_viewers(&self) -> Vec<usize> {
        (0..self.members.len()).filter(|&index| {
            let member = &self.members[index].member;
            member.brain.is_none() && member.ready && member.gameplay.as_ref().is_some_and(|gameplay| gameplay.spawned())
        }).collect()
    }

    fn zombie_broadcast(&mut self, viewers: &[usize], mut encode: impl FnMut(&mut Member) -> Vec<u8>) {
        for &index in viewers {
            let frames = encode(&mut self.members[index].member);
            if !frames.is_empty() { self.members[index].send(("zombies", frames), &self.log); }
        }
    }

    pub(super) fn run_zombies(&mut self) {
        if !self.match_flow.as_ref().is_some_and(|flow| flow.in_game()) { return; }
        if self.zombies.is_none() { return; }
        // The match is lost once every player who has spawned is down.
        let spawned: Vec<_> = self.members.iter().filter_map(|seat| Some((seat.member.team?, seat.member.gameplay.as_ref()?)))
            .filter(|(_, gameplay)| gameplay.spawned()).collect();
        if let Some(&(team, _)) = spawned.first()
            && spawned.iter().all(|(_, gameplay)| gameplay.dead())
            && let Some(flow) = &mut self.match_flow {
            self.log.event("zombie-defeat", serde_json::json!({"instance": self.id}));
            flow.defeat(team.opponent());
            return;
        }
        let Some(mut zombies) = self.zombies.take() else { return };
        let viewers = self.zombie_viewers();
        let now = crate::game::time::since(zombies.started).as_millis() as u64;
        let players: Vec<(usize, [f32; 3])> = viewers.iter().filter_map(|&index| {
            let gameplay = self.members[index].member.gameplay.as_ref()?;
            gameplay.player.alive().then(|| (index, gameplay.player.position.position))
        }).collect();
        // The Ghillie Suit hides its wearer: zombies neither chase nor bite them.
        let hidden: HashSet<usize> = players.iter().map(|&(index, _)| index).filter(|&index| {
            let member = &self.members[index].member;
            member.gameplay.as_ref().is_some_and(|gameplay|
                skill_active(&gameplay.player, crate::game::progression::skill_item::ACTIVE_CAMO, member.server_clock()))
        }).collect();
        let visible: Vec<(usize, [f32; 3])> = players.iter().copied().filter(|(index, _)| !hidden.contains(index)).collect();
        let Some((build, map)) = viewers.first().and_then(|&index| {
            let member = &self.members[index].member;
            Some((member.build, member.match_plan()?.map))
        }) else { self.zombies = Some(zombies); return };
        let mesh = navigation::for_map(build, map);
        let collision = crate::game::collision::for_map(build, map, self.opened_checkpoints());
        // Borrowed apart from the match while its members are told about the zombies.
        let mut roam = self.roam.take();
        let (points, ledges) = match roam.as_mut() {
            Some(roam) => { let roam = roam.get(); (roam.points().to_vec(), Some(roam.ledges())) }
            None => (Vec::new(), None),
        };
        let no_ledges = Ledges::default();
        let ledges = ledges.unwrap_or(&no_ledges);

        // Without navigation data the players' own spawn points are all there is.
        let points = if points.is_empty() {
            viewers.iter().filter_map(|&index| self.members[index].member.match_plan())
                .flat_map(|plan| plan.respawns.iter().flatten().map(|spawn| spawn.position)).collect()
        } else { points };

        if zombies.next_wave_at.is_none() && zombies.waiting == 0 && zombies.alive.iter().all(|z| z.died_at.is_some()) && !players.is_empty() {
            zombies.next_wave_at = Some(now + if zombies.wave == 0 { FIRST_WAVE_DELAY_MS } else { WAVE_PAUSE_MS });
        }
        if zombies.next_wave_at.is_some_and(|at| now >= at) {
            zombies.next_wave_at = None;
            zombies.wave += 1;
            zombies.waiting = wave_size(zombies.wave);
            if zombies.wave % BOSS_WAVES == 0 {
                zombies.boss_due = Some(wave_health(zombies.wave) * BOSS_HEALTH * viewers.len().max(1) as f32);
                zombies.waiting += 1;
            }
            self.revive_zombie_players();
            self.log.event("zombie-wave", serde_json::json!({"instance": self.id, "wave": zombies.wave, "zombies": zombies.waiting}));
        }

        self.arm_zombie_players(&mut zombies, &viewers, now);

        // Dying ends the streak and the boost.
        for &index in &viewers {
            let member = &self.members[index].member;
            let conn = member.conn();
            let dead = member.gameplay.as_ref().is_some_and(|gameplay| !gameplay.player.alive());
            if dead { zombies.streaks.remove(&conn); }
            if zombies.boosts.get(&conn).is_some_and(|&until| dead || now >= until) {
                zombies.boosts.remove(&conn);
                self.set_hot_shot_status(conn, None);
            }
            if zombies.boosts.contains_key(&conn) { self.start_boost(index); }
        }

        // Late viewers (joins, slow loads) receive every living zombie as it stands.
        zombies.viewers.retain(|conn| viewers.iter().any(|&index| self.members[index].member.conn() == *conn));
        let new: Vec<usize> = viewers.iter().copied().filter(|&index| !zombies.viewers.contains(&self.members[index].member.conn())).collect();
        for &index in &new {
            zombies.viewers.insert(self.members[index].member.conn());
            for zombie in zombies.alive.iter_mut().filter(|z| z.died_at.is_none()) {
                zombie.planned_at = 0;
                zombie.path.clear();
                self.zombie_broadcast(&[index], |member| {
                    let clock = member.gameplay.as_ref().map_or(0, |g| g.player.snapshot_clock(member.build, member.server_clock()));
                    creation(member.build, &mut member.ids, zombies.template, zombies.faction, zombie, clock)
                });
            }
        }

        // The players are team Alpha: their kills show on their side of the score, the wave on the other.
        let score = [zombies.kills as i32, zombies.wave as i32];
        if self.match_flow.as_ref().is_some_and(|flow| flow.scores() != score) {
            if let Some(flow) = &mut self.match_flow { flow.set_scores(score); }
            self.send_scores(score);
        } else {
            self.zombie_broadcast(&new, |member| crate::game::match_info::team_scores(member.build, score));
        }

        // A few per tick, so a wave does not arrive in one burst.
        for _ in 0..3 {
            if zombies.waiting == 0 || zombies.alive.iter().filter(|z| z.died_at.is_none()).count() >= MAX_ALIVE { break; }
            // Some map points lie inside or against models: try a few for one with room around it that nobody sees.
            let hidden = |at: [f32; 3]| collision.as_ref()
                .is_none_or(|collision| players.iter().all(|&(_, player)| !in_sight(collision, player, at)));
            let (mut chosen, mut chosen_has_room) = (None, false);
            for _ in 0..8 {
                let Some(mut at) = zombies.spawn_point(&points, &players, hidden) else { break };
                if let Some(snapped) = mesh.and_then(|mesh| mesh.snap(at)) { at = snapped; }
                let room = collision.as_ref().is_none_or(|collision| has_room(collision, at));
                if room || !chosen_has_room { (chosen, chosen_has_room) = (Some(at), room); }
                if room && hidden(at) { break; }
            }
            let Some(position) = chosen else { break };
            let entity = Id { low: FIRST_HANDLE + u64::from(zombies.serial), ..LOCAL_PLAYER };
            zombies.serial += 1;
            zombies.waiting -= 1;
            let boss = zombies.boss_due.take();
            let zombie = Zombie { entity, position, heading: 0., health: boss.unwrap_or(wave_health(zombies.wave)), boss: boss.is_some(), path: Vec::new(), goal: position, born_at: now, anchor: (position, now),
                seed: zombies.serial, plan_id: 0, moved_at: now,
                planned_at: 0, next_bite_at: 0, bite: None, died_at: None, dot: None, retreating: false, stunned_until: 0 };
            self.zombie_broadcast(&viewers, |member| {
                let clock = member.gameplay.as_ref().map_or(0, |g| g.player.snapshot_clock(member.build, member.server_clock()));
                creation(member.build, &mut member.ids, zombies.template, zombies.faction, &zombie, clock)
            });
            zombies.alive.push(zombie);
        }

        // Stuck zombies leave and count as not yet spawned.
        let stuck: Vec<Id> = zombies.alive.iter_mut().filter(|z| z.died_at.is_none()).filter_map(|zombie| {
            let near = visible.is_empty() || players.iter().any(|&(_, at)| flat(zombie.position, at) <= 2. * RING);
            if near || zombie.bite.is_some() || distance(zombie.position, zombie.anchor.0) >= STUCK_DISTANCE {
                zombie.anchor = (zombie.position, now);
                return None;
            }
            (now >= zombie.anchor.1 + STUCK_MS).then_some(zombie.entity)
        }).collect();
        for &entity in &stuck {
            if let Some(boss) = zombies.alive.iter().find(|zombie| zombie.entity == entity && zombie.boss) {
                zombies.boss_due = Some(boss.health);
            }
            zombies.alive.retain(|zombie| zombie.entity != entity);
            zombies.waiting += 1;
            self.zombie_broadcast(&viewers, |member| events::remove_entity(member.build, entity, &member.ids));
            self.log.event("zombie-respawned", serde_json::json!({"instance": self.id, "reason": "stuck"}));
        }

        let mut bites = Vec::new();
        let wave = zombies.wave;
        for zombie in zombies.alive.iter_mut().filter(|z| z.died_at.is_none()) {
            let dt = now.saturating_sub(zombie.moved_at) as f32 / 1000.;
            zombie.moved_at = now;
            if now < zombie.born_at + SETTLE_MS { continue; }
            if let Some((at, victim)) = zombie.bite {
                if now >= at {
                    zombie.bite = None;
                    if visible.iter().any(|&(index, position)| index == victim && flat(zombie.position, position) <= MELEE_RANGE + MELEE_SLACK
                        && (zombie.position[1] - position[1]).abs() < 2.) {
                        bites.push((victim, zombie.entity, zombie.position, if zombie.boss { boss_damage(wave) } else { MELEE_DAMAGE }));
                    }
                }
                continue;
            }
            if now < zombie.stunned_until {
                zombie.bite = None;
                zombie.anchor = (zombie.position, now);
                if !zombie.path.is_empty() {
                    zombie.path.clear();
                    zombie.plan_id += 1;
                    let halt = MotionPlan::stop(zombie.entity, zombie.plan_id, zombie.position, zombie.heading);
                    self.zombie_broadcast(&viewers, |member| halt.encode(member.build, &member.ids, MotionPlan::MIN_ELAPSED_MS));
                }
                continue;
            }
            let step = zombie.pace(wave) * dt;
            crate::game::practice_horde::advance(&mut zombie.position, &mut zombie.path, step);
            let closest = |list: &mut dyn Iterator<Item = (usize, [f32; 3])>| list
                .min_by(|a, b| flat(zombie.position, a.1).total_cmp(&flat(zombie.position, b.1)));
            let chased = closest(&mut visible.iter().copied());
            // With nobody left to see, it backs away from a hidden player who is near.
            let shunned = if chased.is_some() { None } else {
                closest(&mut players.iter().copied()).filter(|&(_, at)| flat(zombie.position, at) <= RETREAT_RANGE)
            };
            let retreating = chased.is_none();
            if retreating != zombie.retreating {
                zombie.retreating = retreating;
                zombie.planned_at = 0;
                if !zombie.path.is_empty() {
                    zombie.path.clear();
                    zombie.plan_id += 1;
                    let halt = MotionPlan::stop(zombie.entity, zombie.plan_id, zombie.position, zombie.heading);
                    self.zombie_broadcast(&viewers, |member| halt.encode(member.build, &member.ids, MotionPlan::MIN_ELAPSED_MS));
                }
            }
            let Some((victim, target)) = chased.or(shunned) else { continue };
            zombie.heading = (target[0] - zombie.position[0]).atan2(target[2] - zombie.position[2]);
            let mut plan = None;
            if retreating {
                if zombie.path.is_empty() || now >= zombie.planned_at + REPLAN_MS {
                    let away = flat(zombie.position, target).max(0.1);
                    let back = [zombie.position[0] + (zombie.position[0] - target[0]) / away * RETREAT_STEP, zombie.position[1],
                        zombie.position[2] + (zombie.position[2] - target[2]) / away * RETREAT_STEP];
                    let goal = mesh.and_then(|mesh| mesh.snap(back)).filter(|at| (at[1] - back[1]).abs() < 2.);
                    zombie.planned_at = now;
                    let path: Vec<[f32; 3]> = goal.map(|goal| mesh.map_or_else(Vec::new, |mesh| mesh.route(zombie.position, goal)))
                        .unwrap_or_default();
                    let mut path = if path.is_empty() && mesh.is_none() { vec![back] } else { path };
                    let mut previous = zombie.position;
                    path.retain(|&point| {
                        let keep = distance(previous, point) > 0.1;
                        if keep { previous = point; }
                        keep
                    });
                    if !path.is_empty() {
                        zombie.path = path;
                        zombie.plan_id += 1;
                        let mut next = MotionPlan::through(zombie.entity, zombie.plan_id, zombie.position, &zombie.path, zombie.pace(wave), zombie.heading, None);
                        next.motion_group = 1;
                        plan = Some(next);
                    }
                }
            } else if flat(zombie.position, target) <= MELEE_RANGE && (zombie.position[1] - target[1]).abs() < 2. {
                let bite = now >= zombie.next_bite_at;
                if bite { (zombie.bite, zombie.next_bite_at) = (Some((now + MELEE_WINDUP_MS, victim)), now + MELEE_INTERVAL_MS); }
                if bite || !zombie.path.is_empty() {
                    zombie.plan_id += 1;
                    zombie.path.clear();
                    plan = Some(MotionPlan::stop(zombie.entity, zombie.plan_id, zombie.position, zombie.heading));
                }
            } else if zombie.path.is_empty() || now >= zombie.planned_at + REPLAN_LIMIT_MS
                || now >= zombie.planned_at + REPLAN_MS && flat(zombie.goal, target) > REPLAN_SHIFT {
                // Close up, each heads for its own side of the player.
                let goal = if flat(zombie.position, target) > 2. * RING {
                    let ring = ring_goal(zombie.seed, target);
                    mesh.and_then(|mesh| mesh.snap(ring)).filter(|at| (at[1] - target[1]).abs() < 1.).unwrap_or(target)
                } else { target };
                // The bots' routing: around walls, climbing and dropping down ledges. Each zombie dislikes other
                // patches of floor, so where there are several ways they do not all take the same one.
                let seed = zombie.seed;
                let dislike = |at: [f32; 3]| {
                    let cell = ((at[0] / 6.).floor() as i32 as u32).wrapping_mul(31) ^ (at[2] / 6.).floor() as i32 as u32;
                    trait_of(seed, cell.wrapping_add(3)) * 1.5
                };
                let legs = mesh.map(|mesh| mesh.route_over_avoiding(ledges, true, zombie.position, goal, &dislike, &|_, _| false))
                    .unwrap_or_default();
                let (mut path, mut fixed) = (Vec::new(), Vec::new());
                for leg in legs {
                    let (points, exact): (Vec<[f32; 3]>, bool) = match leg {
                        Leg::Walk(point) => (vec![point], false),
                        Leg::Climb(ledge) => (vec![ledge.foot_centre(), ledge.top_centre()], true),
                        Leg::Drop(ledge) => (vec![ledge.top_centre(), ledge.foot_centre()], true),
                    };
                    if exact && let Some(last) = fixed.last_mut() { *last = true; }
                    fixed.extend(std::iter::repeat_n(exact, points.len()));
                    path.extend(points);
                }
                if path.is_empty() { (path, fixed) = (vec![goal], vec![false]); }
                spread(seed, zombie.position, &mut path, &fixed, |at| mesh.and_then(|mesh| mesh.snap(at)));
                // Segments without length would give the client two points at one time.
                let mut previous = zombie.position;
                path.retain(|&point| {
                    let keep = distance(previous, point) > 0.1;
                    if keep { previous = point; }
                    keep
                });
                (zombie.goal, zombie.planned_at) = (target, now);
                if !path.is_empty() {
                    zombie.path = path;
                    zombie.plan_id += 1;
                    let mut next = MotionPlan::through(zombie.entity, zombie.plan_id, zombie.position, &zombie.path, zombie.pace(wave), zombie.heading, None);
                    next.motion_group = 1;
                    plan = Some(next);
                }
            }
            if let Some(plan) = plan {
                self.zombie_broadcast(&viewers, |member| plan.encode(member.build, &member.ids, MotionPlan::MIN_ELAPSED_MS));
            }
        }

        let mut ticks = Vec::new();
        for zombie in zombies.alive.iter_mut().filter(|z| z.died_at.is_none()) {
            let Some(dot) = zombie.dot.as_mut() else { continue };
            if now >= dot.next && dot.next <= dot.until {
                dot.next += dot.tick_ms.max(1);
                ticks.push((zombie.entity, *dot, zombie.position));
            }
            if now >= dot.until { zombie.dot = None; }
        }

        zombies.alive.retain(|zombie| {
            let gone = zombie.died_at.is_some_and(|at| now >= at + DESPAWN_MS);
            if gone { self.zombie_broadcast(&viewers, |member| events::remove_entity(member.build, zombie.entity, &member.ids)); }
            !gone
        });
        self.zombies = Some(zombies);
        self.roam = roam;

        for (entity, dot, at) in ticks {
            let Some(source) = self.index_of(dot.conn) else { continue };
            self.hurt_zombie(source, entity, dot.weapon, dot.origin, above(at, BODY_HEIGHT), TargetPart::Body, dot.damage, None);
        }

        for (victim, source, from, amount) in bites {
            let Some(gameplay) = self.members[victim].member.gameplay.as_ref().filter(|g| g.player.alive()) else { continue };
            let impact = gameplay.player.position.position;
            let health = gameplay.player.health;
            self.zombie_broadcast(&[victim], |member| damage_feedback::Hit { source, target: LOCAL_PLAYER, weapon: Id::NULL,
                origin: from, position: impact, part: TargetPart::Body, damage: amount,
                health_lost: amount.min(health).ceil() as i32, killed: false }.message(member.build, &mut member.ids));
            // The match's own damage and death handling, so health, death screen and respawn work as usual.
            self.damage_player(victim, victim, Id::NULL, PlayerHit { origin: from, impact, part: TargetPart::Body,
                amount, rewind: 0, melee: false, hard_headed: false });
        }
    }

    /// Applies a player's accepted shot to the zombies their client says it may have hit.
    pub(super) fn shoot_zombies(&mut self, shooter: usize, shot: &AcceptedShot) {
        let Some(mut zombies) = self.zombies.take() else { return };
        let build = self.members[shooter].member.build;
        let Some(weapon) = build.combat.weapons.get(&shot.action.item_type) else { self.zombies = Some(zombies); return };
        if shot.action.rays.len() > shot.rounds as usize * weapon.bullets_per_round as usize { self.zombies = Some(zombies); return; }
        for ray in &shot.action.rays {
            let (Some(_), Some(origin)) = (ray.shot, ray.origin) else { continue };
            let length = distance(origin, ray.end);
            if length == 0. { continue; }
            let finish: [f32; 3] = std::array::from_fn(|axis| ray.end[axis] + (ray.end[axis] - origin[axis]) / length * SHOT_DEPTH);
            let Some((index, fraction, range, part)) = zombies.alive.iter().enumerate()
                .filter(|(_, zombie)| zombie.died_at.is_none() && ray.agents.contains(&zombie.entity))
                .filter_map(|(index, zombie)| practice_targets::intersect_segment(origin, finish,
                    Spawn { position: zombie.position, angle: 0. }, &HITBOXES).map(|(t, range, part)| (index, t, range, part)))
                .min_by(|a, b| a.1.total_cmp(&b.1)) else { continue };
            let damage = practice_targets::damage(weapon, shot.bonus, range, part);
            if damage <= 0. { continue; }
            let entity = zombies.alive[index].entity;
            let impact = std::array::from_fn(|axis| origin[axis] + fraction * (finish[axis] - origin[axis]));
            // Put back for the shared damage handling.
            self.zombies = Some(zombies);
            self.hurt_zombie(shooter, entity, shot.action.item_type, origin, impact, part, damage, Some(shot.action.item));
            let Some(back) = self.zombies.take() else { return };
            zombies = back;
        }
        self.zombies = Some(zombies);
    }

    /// The living zombies as targets: a number that stands for a connection, the entity and where its feet are.
    pub(super) fn zombie_targets(&self) -> Vec<(usize, Id, [f32; 3])> {
        self.zombies.iter().flat_map(|zombies| zombies.alive.iter()).filter(|zombie| zombie.died_at.is_none())
            .map(|zombie| (FIRST_TARGET + zombie.seed as usize, zombie.entity, zombie.position)).collect()
    }

    /// Damages one zombie for `source`: health, hit marker, and on a kill the score, streak and magazine. `gun` is
    /// the weapon instance that fired; without one the magazine goes to the weapon in hand.
    pub(super) fn hurt_zombie(&mut self, source: usize, entity: Id, weapon: Id, origin: [f32; 3], impact: [f32; 3],
        part: TargetPart, damage: f32, gun: Option<Id>) {
        if damage <= 0. { return; }
        let Some(mut zombies) = self.zombies.take() else { return };
        let viewers = self.zombie_viewers();
        let now = crate::game::time::since(zombies.started).as_millis() as u64;
        let Some(zombie) = zombies.alive.iter_mut().find(|zombie| zombie.entity == entity && zombie.died_at.is_none()) else {
            self.zombies = Some(zombies);
            return;
        };
        let previous = zombie.health.ceil() as i32;
        let damage = if now < zombies.insta_kill_until && !zombie.boss { zombie.health } else { damage };
        let applied = damage.min(zombie.health);
        zombie.health -= applied;
        let (health, killed) = (zombie.health.ceil() as i32, zombie.health <= 0.);
        if killed {
            zombie.died_at = Some(now);
            zombie.path.clear();
            zombie.dot = None;
        }
        self.zombie_broadcast(&viewers, |member| {
            let clock = member.gameplay.as_ref().map_or(0, |g| g.player.snapshot_clock(member.build, member.server_clock()));
            events::health_snapshot(member.build, entity, clock, health, &member.ids)
        });
        if viewers.contains(&source) {
            self.zombie_broadcast(&[source], |member| damage_feedback::Hit { source: LOCAL_PLAYER, target: entity,
                weapon, origin, position: impact, part, damage: applied, health_lost: previous - health,
                killed }.message(member.build, &mut member.ids));
        }
        if killed {
            zombies.kills += 1;
            self.members[source].member.stats.kills += 1;
            let (conn, build) = (self.members[source].member.conn(), self.members[source].member.build);
            let streak = zombies.streaks.entry(conn).or_default();
            *streak += 1;
            if *streak % STREAK == 0 && let Some(status) = adrenaline(build) {
                zombies.boosts.insert(conn, now + BOOST_MS);
                // A boost still running ends first, so that its effect does not stay behind.
                self.set_hot_shot_status(conn, None);
                self.log.event("zombie-boost", serde_json::json!({"instance": self.id, "conn": conn}));
                self.set_timed_status(conn, status, BOOST_MS);
            }
            // Ultimate charge, as for a soldier.
            let member = &mut self.members[source].member;
            if let Some(gameplay) = member.gameplay.as_mut() {
                let player = &mut gameplay.player;
                let frames = player.abilities.add_charge(member.build, &player.inventory,
                    crate::game::abilities::ChargeEvent::Kill, &member.ids);
                if !frames.is_empty() { self.members[source].send(("zombie-charge", frames), &self.log); }
            }
            // One magazine, added to the reserve.
            let member = &mut self.members[source].member;
            if let Some(gameplay) = member.gameplay.as_mut()
                && let Some(gun) = gun.or_else(|| gameplay.player.inventory.held_weapon().map(|held| held.item)) {
                let frames = gameplay.player.inventory.add_reserve_magazine(member.build, gun, LOCAL_PLAYER, &member.ids);
                if !frames.is_empty() { self.members[source].send(("zombie-ammo", frames), &self.log); }
            }
        }
        let power_up = (killed && !zombies.nuking && zombies.roll(100) < zombies.power_up_chance).then(|| zombies.roll(3));
        self.zombies = Some(zombies);
        match power_up {
            Some(0) => self.zombie_power_up(source, PowerUp::InstaKill),
            Some(1) => self.zombie_power_up(source, PowerUp::Nuke),
            Some(_) => self.zombie_power_up(source, PowerUp::EndlessMagazine),
            None => {}
        }
    }

    /// A power-up counts for the whole team. The nuke kills every living zombie but a boss, for the player who got it.
    pub(super) fn zombie_power_up(&mut self, source: usize, power_up: PowerUp) {
        let Some(zombies) = self.zombies.as_mut() else { return };
        let now = crate::game::time::since(zombies.started).as_millis() as u64;
        self.log.event("zombie-power-up", serde_json::json!({"instance": self.id, "kind": format!("{power_up:?}")}));
        self.zombie_say(match power_up {
            PowerUp::InstaKill => "[Zombies] INSTA-KILL for 15 seconds! (not on the boss)",
            PowerUp::Nuke => "[Zombies] NUKE! Every zombie but the boss is dead.",
            PowerUp::EndlessMagazine => "[Zombies] NO RELOADING for 15 seconds!",
        });
        let Some(zombies) = self.zombies.as_mut() else { return };
        match power_up {
            PowerUp::InstaKill => zombies.insta_kill_until = now + POWER_UP_MS,
            PowerUp::EndlessMagazine => zombies.endless_until = now + POWER_UP_MS,
            PowerUp::Nuke => {
                zombies.nuking = true;
                let targets: Vec<(Id, [f32; 3])> = zombies.alive.iter().filter(|z| z.died_at.is_none() && !z.boss)
                    .map(|z| (z.entity, z.position)).collect();
                for (entity, at) in targets {
                    self.hurt_zombie(source, entity, Id::NULL, at, above(at, BODY_HEIGHT), TargetPart::Body, f32::MAX, None);
                }
                if let Some(zombies) = self.zombies.as_mut() { zombies.nuking = false; }
            }
        }
    }

    /// Writes into the match's chat, which the proxy runs.
    fn zombie_say(&self, text: &'static str) {
        let Some(proxy) = self.instances.proxy.clone() else { return };
        let Some(plan) = self.members.iter().find_map(|seat| seat.member.match_plan()) else { return };
        let (id, log) = (plan.instance(), self.log.clone());
        tokio::spawn(async move {
            if let Err(error) = proxy.announce(&id, text).await {
                log.event("zombie-chat-failed", serde_json::json!({"error": format!("{error:#}")}));
            }
        });
    }

    /// The dead come back when a new wave starts, as long as somebody survived to see it.
    fn revive_zombie_players(&mut self) {
        for index in 0..self.members.len() {
            if !self.members[index].member.gameplay.as_ref().is_some_and(|gameplay| gameplay.spawned() && gameplay.dead()) { continue; }
            self.choose_respawn(index);
            let seat = &mut self.members[index];
            let member = &mut seat.member;
            let now = member.server_clock();
            let Some(gameplay) = member.gameplay.as_mut() else { continue };
            match gameplay.respawn_chosen(member.build, &mut member.ids, now) {
                Ok(frames) => {
                    gameplay.died_at = None;
                    seat.send(("zombie-revive", frames), &self.log);
                }
                Err(error) => self.log.event("zombie-revive-failed", serde_json::json!({"conn": member.conn(), "error": format!("{error:#}")})),
            }
        }
    }

    /// Gives every living player the wave's weapons, also after they chose others, and keeps magazines full while
    /// that power-up runs.
    fn arm_zombie_players(&mut self, zombies: &mut Zombies, viewers: &[usize], now: u64) {
        let refill = now < zombies.endless_until && now >= zombies.next_refill;
        if refill { zombies.next_refill = now + REFILL_MS; }
        for &index in viewers {
            let member = &mut self.members[index].member;
            let (conn, build, clock) = (member.conn(), member.build, member.server_clock());
            let Some(gameplay) = member.gameplay.as_mut().filter(|gameplay| gameplay.player.alive()) else { continue };
            let player = &mut gameplay.player;
            let mut frames = Vec::new();
            let mut armed = false;
            if let Some(loadout) = wave_loadout(zombies.wave, conn)
                && player.loadout_contents.as_ref() != Some(loadout) && !zombies.unarmed.contains(&conn) {
                match player.force_loadout(build, loadout, &mut member.ids) {
                    Ok(granted) => { frames = granted; armed = true; }
                    Err(error) => {
                        zombies.unarmed.insert(conn);
                        self.log.event("zombie-weapons-failed", serde_json::json!({"conn": conn, "error": format!("{error:#}")}));
                    }
                }
            }
            if refill {
                player.inventory.refill_magazines();
                frames.extend(crate::game::inventory::ammo_snapshot(build, LOCAL_PLAYER, &player.inventory.ammunition(), &member.ids));
            }
            let bonus = (zombies.wave / HEALTH_BONUS_WAVES) as i32 * HEALTH_BONUS;
            let told = (player.incarnation, bonus);
            if bonus > 0 && zombies.fortified.get(&conn) != Some(&told) && let Some(attribute) = health_attribute(build) {
                zombies.fortified.insert(conn, told);
                frames.extend(events::announce(build, &mut member.ids, &[attribute.attribute]));
                frames.extend(player.set_zombie_health(build, attribute, bonus, &member.ids, clock));
            }
            if !frames.is_empty() { self.members[index].send(("zombie-weapons", frames), &self.log); }
            if armed { self.show(index); }
        }
    }

    /// Stuns or blinds the zombies that `covered` accepts.
    pub(super) fn stun_zombies(&mut self, ms: u64, covered: impl Fn([f32; 3]) -> bool) {
        let Some(zombies) = self.zombies.as_mut() else { return };
        let now = crate::game::time::since(zombies.started).as_millis() as u64;
        for zombie in zombies.alive.iter_mut().filter(|z| z.died_at.is_none() && covered(z.position)) {
            zombie.stunned_until = zombie.stunned_until.max(now + ms);
        }
    }

    /// A Spiderbot shocks the zombie it reaches, then needs a moment before the next.
    pub(super) fn spiderbot_zap(&mut self, owner: usize, weapon: Id, at: [f32; 3]) {
        let conn = self.members[owner].member.conn();
        let Some(zombies) = self.zombies.as_mut() else { return };
        let now = crate::game::time::since(zombies.started).as_millis() as u64;
        if zombies.zaps.get(&conn).is_some_and(|&ready| now < ready) { return; }
        let Some((_, entity, feet)) = self.zombie_targets().into_iter()
            .filter(|&(_, _, feet)| distance(at, feet) <= ZAP_RANGE)
            .min_by(|a, b| distance(at, a.2).total_cmp(&distance(at, b.2))) else { return };
        if let Some(zombies) = self.zombies.as_mut() { zombies.zaps.insert(conn, now + ZAP_INTERVAL_MS); }
        self.stun_zombies(ZAP_STUN_MS, |other| other == feet);
        self.hurt_zombie(owner, entity, weapon, at, above(feet, BODY_HEIGHT), TargetPart::Body, ZAP_DAMAGE, None);
    }

    /// An explosion, pulse or area tick: `amount` gives the damage for a zombie standing at a point.
    pub(super) fn blast_zombies(&mut self, source: usize, weapon: Id, origin: [f32; 3], amount: impl Fn([f32; 3]) -> f32) {
        for (_, entity, feet) in self.zombie_targets() {
            let damage = amount(feet);
            self.hurt_zombie(source, entity, weapon, origin, above(feet, BODY_HEIGHT), TargetPart::Body, damage, None);
        }
    }

    /// Sets the zombies that `covered` accepts on fire (or shocks them): `damage` every `tick_ms` for `lasts_ms`,
    /// first after `first_ms`. Renewing a running one keeps its rhythm.
    pub(super) fn burn_zombies(&mut self, source: usize, weapon: Id, origin: [f32; 3], damage: f32,
        first_ms: u64, tick_ms: u64, lasts_ms: u64, covered: impl Fn([f32; 3]) -> bool) {
        let conn = self.members[source].member.conn();
        let Some(zombies) = self.zombies.as_mut() else { return };
        let now = crate::game::time::since(zombies.started).as_millis() as u64;
        for zombie in zombies.alive.iter_mut().filter(|z| z.died_at.is_none() && covered(z.position)) {
            let next = zombie.dot.filter(|dot| now < dot.until).map_or(now + first_ms, |dot| dot.next);
            zombie.dot = Some(Dot { conn, weapon, origin, damage, tick_ms, until: now + lasts_ms, next });
        }
    }
}

#[cfg(test)]
#[path = "instance_zombies_tests.rs"]
mod tests;
