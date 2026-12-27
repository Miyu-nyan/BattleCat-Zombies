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
/// Kills without dying that earn a speed boost, and how long it lasts.
const STREAK: u32 = 10;
const BOOST_MS: u64 = 10_000;
const SPEED: f32 = 3.8;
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
const SPAWN_DISTANCE: f32 = 15.;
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
}

impl Zombie {
    fn pace(&self) -> f32 { SPEED * (0.92 + 0.16 * trait_of(self.seed, 4)) }
}

pub(super) struct Zombies {
    template: Id,
    faction: Id,
    wave: u32,
    kills: u32,
    /// Per player: kills since their last death.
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
}

fn wave_size(wave: u32) -> u32 { FIRST_WAVE + WAVE_GROWTH * (wave - 1) }

fn flat(a: [f32; 3], b: [f32; 3]) -> f32 { (a[0] - b[0]).hypot(a[2] - b[2]) }

impl Zombies {
    /// None for every mode but Team Deathmatch, and for builds without zombie assets.
    pub(super) fn new(build: &Build, mode: &str) -> Option<Self> {
        let horde = build.practice.horde.as_ref().filter(|_| mode == MODE)?;
        let started = crate::game::time::now();
        let random = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos() as u64 | 1;
        Some(Self { template: horde.zombie, faction: horde.zombie_faction, wave: 0, kills: 0, streaks: HashMap::new(), boosts: HashMap::new(), waiting: 0, next_wave_at: None, serial: 0,
            alive: Vec::new(), viewers: HashSet::new(), random, started })
    }

    fn roll(&mut self, below: usize) -> usize {
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        (self.random % below.max(1) as u64) as usize
    }

    /// A random point of the map away from every player; the farthest one if none is far enough.
    fn spawn_point(&mut self, points: &[[f32; 3]], players: &[(usize, [f32; 3])]) -> Option<[f32; 3]> {
        let nearest = |at: [f32; 3]| players.iter().map(|&(_, player)| flat(at, player)).fold(f32::INFINITY, f32::min);
        let far: Vec<[f32; 3]> = points.iter().copied().filter(|&at| nearest(at) >= SPAWN_DISTANCE).collect();
        if far.is_empty() { return points.iter().copied().max_by(|a, b| nearest(*a).total_cmp(&nearest(*b))); }
        let index = self.roll(far.len());
        Some(far[index])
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
        let Some(mut zombies) = self.zombies.take() else { return };
        let viewers = self.zombie_viewers();
        let now = crate::game::time::since(zombies.started).as_millis() as u64;
        let players: Vec<(usize, [f32; 3])> = viewers.iter().filter_map(|&index| {
            let gameplay = self.members[index].member.gameplay.as_ref()?;
            gameplay.player.alive().then(|| (index, gameplay.player.position.position))
        }).collect();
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
            self.log.event("zombie-wave", serde_json::json!({"instance": self.id, "wave": zombies.wave, "zombies": zombies.waiting}));
        }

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
            // Some map points lie inside or against models: try a few for one with room around it.
            let mut chosen = None;
            for _ in 0..8 {
                let Some(mut at) = zombies.spawn_point(&points, &players) else { break };
                if let Some(snapped) = mesh.and_then(|mesh| mesh.snap(at)) { at = snapped; }
                chosen = Some(at);
                if collision.as_ref().is_none_or(|collision| has_room(collision, at)) { break; }
            }
            let Some(position) = chosen else { break };
            let entity = Id { low: FIRST_HANDLE + u64::from(zombies.serial), ..LOCAL_PLAYER };
            zombies.serial += 1;
            zombies.waiting -= 1;
            let zombie = Zombie { entity, position, heading: 0., health: HEALTH, path: Vec::new(), goal: position, born_at: now, anchor: (position, now),
                seed: zombies.serial, plan_id: 0, moved_at: now,
                planned_at: 0, next_bite_at: 0, bite: None, died_at: None };
            self.zombie_broadcast(&viewers, |member| {
                let clock = member.gameplay.as_ref().map_or(0, |g| g.player.snapshot_clock(member.build, member.server_clock()));
                creation(member.build, &mut member.ids, zombies.template, zombies.faction, &zombie, clock)
            });
            zombies.alive.push(zombie);
        }

        // Stuck zombies leave and count as not yet spawned.
        let stuck: Vec<Id> = zombies.alive.iter_mut().filter(|z| z.died_at.is_none()).filter_map(|zombie| {
            let near = players.is_empty() || players.iter().any(|&(_, at)| flat(zombie.position, at) <= 2. * RING);
            if near || zombie.bite.is_some() || distance(zombie.position, zombie.anchor.0) >= STUCK_DISTANCE {
                zombie.anchor = (zombie.position, now);
                return None;
            }
            (now >= zombie.anchor.1 + STUCK_MS).then_some(zombie.entity)
        }).collect();
        for &entity in &stuck {
            zombies.alive.retain(|zombie| zombie.entity != entity);
            zombies.waiting += 1;
            self.zombie_broadcast(&viewers, |member| events::remove_entity(member.build, entity, &member.ids));
            self.log.event("zombie-respawned", serde_json::json!({"instance": self.id, "reason": "stuck"}));
        }

        let mut bites = Vec::new();
        for zombie in zombies.alive.iter_mut().filter(|z| z.died_at.is_none()) {
            let dt = now.saturating_sub(zombie.moved_at) as f32 / 1000.;
            zombie.moved_at = now;
            if now < zombie.born_at + SETTLE_MS { continue; }
            if let Some((at, victim)) = zombie.bite {
                if now >= at {
                    zombie.bite = None;
                    if players.iter().any(|&(index, position)| index == victim && flat(zombie.position, position) <= MELEE_RANGE + MELEE_SLACK
                        && (zombie.position[1] - position[1]).abs() < 2.) {
                        bites.push((victim, zombie.entity, zombie.position));
                    }
                }
                continue;
            }
            let step = zombie.pace() * dt;
            crate::game::practice_horde::advance(&mut zombie.position, &mut zombie.path, step);
            let Some(&(victim, target)) = players.iter().min_by(|a, b| flat(zombie.position, a.1).total_cmp(&flat(zombie.position, b.1))) else { continue };
            zombie.heading = (target[0] - zombie.position[0]).atan2(target[2] - zombie.position[2]);
            let mut plan = None;
            if flat(zombie.position, target) <= MELEE_RANGE && (zombie.position[1] - target[1]).abs() < 2. {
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
                    let mut next = MotionPlan::through(zombie.entity, zombie.plan_id, zombie.position, &zombie.path, zombie.pace(), zombie.heading, None);
                    next.motion_group = 1;
                    plan = Some(next);
                }
            }
            if let Some(plan) = plan {
                self.zombie_broadcast(&viewers, |member| plan.encode(member.build, &member.ids, MotionPlan::MIN_ELAPSED_MS));
            }
        }

        zombies.alive.retain(|zombie| {
            let gone = zombie.died_at.is_some_and(|at| now >= at + DESPAWN_MS);
            if gone { self.zombie_broadcast(&viewers, |member| events::remove_entity(member.build, zombie.entity, &member.ids)); }
            !gone
        });
        self.zombies = Some(zombies);
        self.roam = roam;

        for (victim, source, from) in bites {
            let Some(gameplay) = self.members[victim].member.gameplay.as_ref().filter(|g| g.player.alive()) else { continue };
            let impact = gameplay.player.position.position;
            let health = gameplay.player.health;
            self.zombie_broadcast(&[victim], |member| damage_feedback::Hit { source, target: LOCAL_PLAYER, weapon: Id::NULL,
                origin: from, position: impact, part: TargetPart::Body, damage: MELEE_DAMAGE,
                health_lost: MELEE_DAMAGE.min(health).ceil() as i32, killed: false }.message(member.build, &mut member.ids));
            // The match's own damage and death handling, so health, death screen and respawn work as usual.
            self.damage_player(victim, victim, Id::NULL, PlayerHit { origin: from, impact, part: TargetPart::Body,
                amount: MELEE_DAMAGE, rewind: 0, melee: false, hard_headed: false });
        }
    }

    /// Applies a player's accepted shot to the zombies their client says it may have hit.
    pub(super) fn shoot_zombies(&mut self, shooter: usize, shot: &AcceptedShot) {
        let Some(mut zombies) = self.zombies.take() else { return };
        let viewers = self.zombie_viewers();
        let now = crate::game::time::since(zombies.started).as_millis() as u64;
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
            let zombie = &mut zombies.alive[index];
            let previous = zombie.health.ceil() as i32;
            let applied = damage.min(zombie.health);
            zombie.health -= applied;
            let (entity, health, killed) = (zombie.entity, zombie.health.ceil() as i32, zombie.health <= 0.);
            if killed {
                zombie.died_at = Some(now);
                zombie.path.clear();
            }
            self.zombie_broadcast(&viewers, |member| {
                let clock = member.gameplay.as_ref().map_or(0, |g| g.player.snapshot_clock(member.build, member.server_clock()));
                events::health_snapshot(member.build, entity, clock, health, &member.ids)
            });
            let impact = std::array::from_fn(|axis| origin[axis] + fraction * (finish[axis] - origin[axis]));
            self.zombie_broadcast(&[shooter], |member| damage_feedback::Hit { source: LOCAL_PLAYER, target: entity,
                weapon: shot.action.item_type, origin, position: impact, part, damage: applied, health_lost: previous - health,
                killed }.message(member.build, &mut member.ids));
            if killed {
                zombies.kills += 1;
                self.members[shooter].member.stats.kills += 1;
                let conn = self.members[shooter].member.conn();
                let streak = zombies.streaks.entry(conn).or_default();
                *streak += 1;
                if *streak % STREAK == 0 && let Some(status) = adrenaline(build) {
                    zombies.boosts.insert(conn, now + BOOST_MS);
                    self.set_timed_status(conn, status, BOOST_MS);
                }
                // One magazine of the weapon that killed it, added to the reserve.
                let member = &mut self.members[shooter].member;
                if let Some(gameplay) = member.gameplay.as_mut() {
                    let frames = gameplay.player.inventory.add_reserve_magazine(member.build, shot.action.item, LOCAL_PLAYER, &member.ids);
                    if !frames.is_empty() { self.members[shooter].send(("zombie-ammo", frames), &self.log); }
                }
            }
        }
        self.zombies = Some(zombies);
    }
}

#[cfg(test)]
#[path = "instance_zombies_tests.rs"]
mod tests;
