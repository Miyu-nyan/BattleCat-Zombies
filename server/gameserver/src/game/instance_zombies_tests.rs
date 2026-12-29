use super::*;
use super::super::Status;
use crate::game::world::World;
use crate::wire::IdTable;
use crate::game::{input::Checkpoint, loadout::LoadoutId, match_world};
use crate::game::match_info::GameModeState;
use crate::wire::{FrameReader, Message};
use crate::tickets::Admission;
use tokio::sync::mpsc::{channel, Receiver};

fn player(conn: usize, slot: usize, log: &EventLog) -> (Seat, Receiver<Outgoing>) {
    let build = crate::build::season3();
    let plan = match_world::Plan { roster_size: 4, roster_team_sizes: Some([4, 0]), ..match_world::test_plan(build, 1, 0, slot, 12) };
    let world = World { kind: WorldKind::Match, map: plan.map.world };
    let mut admission = Admission::new(&[0; 32], &build.app_build_id, "test");
    admission.player.profile = format!("00000000-0000-0000-0000-{conn:012x}");
    let mut member = Member::new(build, world, IdTable::default(), admission, log.clone(), conn, Default::default(),
        Default::default(), Vec::new()).with_match(plan);
    member.bootstrap().unwrap();
    member.on_player_ready(0).unwrap();
    let gameplay = member.gameplay.as_mut().unwrap();
    gameplay.on_loadout(build, LoadoutId::Custom(0), &mut member.ids).unwrap();
    gameplay.respawn(build, plan.spawn, &mut member.ids, 0).unwrap();
    gameplay.player.input = Some(Checkpoint { sequence: 1, clock: 0 });
    let (outgoing, queue) = channel(65536);
    (Seat { member, outgoing, slot: slot as u64 }, queue)
}

fn game(players: usize, name: &str) -> (Instance, Vec<Receiver<Outgoing>>) {
    let log = EventLog::open(&std::env::temp_dir().join(format!("battlecat-zombies-{name}-{}", std::process::id()))).unwrap();
    let (seats, queues): (Vec<_>, Vec<_>) = (0..players).map(|slot| player(slot + 1, slot, &log)).unzip();
    let plan = seats[0].member.match_plan().unwrap();
    let now = crate::game::time::now();
    let mut flow = match_world::Flow::new(plan, now - Duration::from_secs(56));
    flow.tick(now - Duration::from_secs(56), 4);
    assert_eq!(flow.tick(now, 4).last().unwrap().state, GameModeState::InGame);
    let status = Status { world: WorldKind::Match, build: "test", members: (1..=players).collect(), joining: Vec::new(),
        match_id: Some(plan.id), profiles: HashMap::new(), load: 0.0, slowest_tick: Duration::ZERO };
    let instances = Arc::new(Instances::new(4, 30, HitChecks::Block));
    let mut instance = Instance { match_flow: Some(flow),
        ..Instance::new(1, None, seats, Duration::from_millis(33), Arc::new(Mutex::new(status)), log, instances) };
    instance.zombies = Zombies::new(crate::build::season3(), "tdm");
    instance.zombies.as_mut().unwrap().power_up_chance = 0;
    (instance, queues)
}

/// Lets the given time pass for the zombies.
fn skip(instance: &mut Instance, ms: u64) {
    instance.zombies.as_mut().unwrap().started -= Duration::from_millis(ms);
    instance.run_zombies();
}

fn opcodes(queue: &mut Receiver<Outgoing>) -> Vec<u32> {
    let mut frames = FrameReader::default();
    while let Ok((_, bytes)) = queue.try_recv() { frames.push(&bytes); }
    std::iter::from_fn(|| frames.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap().opcode as u32).collect()
}

fn alive(instance: &Instance) -> usize { instance.zombies.as_ref().unwrap().alive.iter().filter(|z| z.died_at.is_none()).count() }

fn kill_all(instance: &mut Instance) {
    for zombie in &mut instance.zombies.as_mut().unwrap().alive { zombie.died_at = Some(0); }
}

#[test]
fn only_team_deathmatch_becomes_zombies() {
    let build = crate::build::season3();
    assert!(Zombies::new(build, "tdm").is_some());
    assert!(Zombies::new(build, "domination").is_none());
    assert_eq!((wave_size(1), wave_size(2), wave_size(3), wave_size(4)), (20, 30, 40, 50));
}

#[tokio::test]
async fn every_player_is_told_the_same_zombies_and_waves_grow_by_ten() {
    let (mut instance, mut queues) = game(4, "waves");
    skip(&mut instance, 0);
    for queue in &mut queues { opcodes(queue); }
    skip(&mut instance, FIRST_WAVE_DELAY_MS);
    for wave in 1..=4 {
        for _ in 0..20 { skip(&mut instance, 1); }
        assert_eq!(alive(&instance), (wave_size(wave) as usize).min(MAX_ALIVE), "wave {wave}");
        // The rest of a large wave follows as zombies die.
        let mut total = alive(&instance);
        while instance.zombies.as_ref().unwrap().waiting > 0 {
            kill_all(&mut instance);
            for _ in 0..20 { skip(&mut instance, 1); }
            total += alive(&instance);
        }
        assert_eq!(total, wave_size(wave) as usize, "wave {wave}");
        kill_all(&mut instance);
        skip(&mut instance, DESPAWN_MS);
        skip(&mut instance, WAVE_PAUSE_MS);
    }
    let events = &crate::build::season3().events;
    let zombie_events = [u32::from(events.create_npc), u32::from(events.npc_motion_plan.unwrap())];
    let sent: Vec<usize> = queues.iter_mut().map(|queue| opcodes(queue).iter().filter(|opcode| zombie_events.contains(opcode)).count()).collect();
    assert!(sent[0] > 100 && sent.iter().all(|&count| count == sent[0]), "{sent:?}");
}

#[tokio::test]
async fn a_player_who_arrives_late_receives_the_living_zombies() {
    let (mut instance, mut queues) = game(2, "late");
    instance.members[1].member.ready = false;
    skip(&mut instance, 0);
    skip(&mut instance, FIRST_WAVE_DELAY_MS);
    for _ in 0..20 { skip(&mut instance, 1); }
    assert!(opcodes(&mut queues[1]).is_empty());
    instance.members[1].member.ready = true;
    skip(&mut instance, 1);
    assert!(opcodes(&mut queues[1]).len() >= alive(&instance) * 3);
}

#[tokio::test]
async fn zombies_hurt_and_can_kill_a_player_through_the_match() {
    let (mut instance, _queues) = game(1, "bite");
    skip(&mut instance, 0);
    skip(&mut instance, FIRST_WAVE_DELAY_MS);
    let at = instance.members[0].member.gameplay.as_ref().unwrap().player.position.position;
    let full = instance.members[0].member.gameplay.as_ref().unwrap().player.health;
    let mut hurt = false;
    for _ in 0..40 {
        for zombie in &mut instance.zombies.as_mut().unwrap().alive { zombie.position = at; }
        skip(&mut instance, MELEE_INTERVAL_MS);
        let player = &instance.members[0].member.gameplay.as_ref().unwrap().player;
        hurt |= player.health < full;
        if !player.alive() { break; }
    }
    assert!(hurt);
    assert!(!instance.members[0].member.gameplay.as_ref().unwrap().player.alive());
    assert_eq!(instance.members[0].member.stats.deaths, 1);
}

#[tokio::test]
async fn any_players_shots_wound_and_kill_a_zombie_for_everyone() {
    use crate::game::actions::ProjectileRay;
    let (mut instance, mut queues) = game(2, "shot");
    skip(&mut instance, 0);
    skip(&mut instance, FIRST_WAVE_DELAY_MS);
    for queue in &mut queues { opcodes(queue); }
    let build = crate::build::season3();
    let frame = Message::parse(&fixture!("season3-practice-npc-shot-input")).unwrap();
    let mut action = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().weapon_actions.remove(0);
    let zombie = &mut instance.zombies.as_mut().unwrap().alive[0];
    zombie.position = [0.; 3];
    let entity = zombie.entity;
    action.rays = vec![ProjectileRay { origin: Some([0., 1.1, 5.]), end: [0., 1.1, 0.1], agents: vec![entity], shot: Some((1, 0)), hits: Vec::new() }];
    let held = instance.members[1].member.gameplay.as_ref().unwrap().player.inventory.held_weapon().unwrap();
    action.item = held.item;
    action.item_type = held.item_type;
    let shot = AcceptedShot { action, rounds: 1, bonus: Default::default(), late: None, held: 0 };
    instance.shoot_zombies(1, &shot);
    let health = instance.zombies.as_ref().unwrap().alive[0].health;
    assert!(health < HEALTH, "{health}");
    // The other player sees the health change too.
    assert!(!opcodes(&mut queues[0]).is_empty());
    for _ in 0..30 { instance.shoot_zombies(1, &shot); }
    assert!(instance.zombies.as_ref().unwrap().alive[0].died_at.is_some());
    assert_eq!(instance.members[1].member.stats.kills, 1);
    let after = instance.members[1].member.gameplay.as_ref().unwrap().player.inventory.held_weapon().unwrap();
    assert_eq!(after.ammo.reserve, held.ammo.reserve + held.capacity, "one magazine for the kill");
    skip(&mut instance, 1);
    assert_eq!(instance.match_flow.as_ref().unwrap().scores(), [1, 1], "kills left, wave right");
}

#[test]
fn zombies_take_different_lanes_sides_and_paces() {
    let way = [[0., 0., 10.], [0., 0., 20.], [0., 0., 30.]];
    let lanes: Vec<f32> = (0..30).map(|seed| {
        let mut path = way;
        spread(seed, [0.; 3], &mut path, &[false; 3], Some);
        assert_eq!(path[2], way[2], "the goal stays");
        assert!(path[0][0].abs() <= LANE);
        path[0][0]
    }).collect();
    assert!(lanes.iter().any(|&x| x > 0.5) && lanes.iter().any(|&x| x < -0.5), "{lanes:?}");
    let sides: Vec<[f32; 3]> = (0..8).map(|seed| ring_goal(seed, [0.; 3])).collect();
    assert!(sides.iter().all(|side| (side[0].hypot(side[2]) - RING).abs() < 0.01 && RING < MELEE_RANGE));
    assert!(sides.iter().any(|side| side[0] > 0.) && sides.iter().any(|side| side[0] < 0.));
    let mut exact = way;
    spread(3, [0.; 3], &mut exact, &[true; 3], Some);
    assert_eq!(exact, way, "ledge ends stay exact");
}

#[tokio::test]
async fn a_walking_zombie_keeps_its_path_while_its_player_stands_still() {
    let (mut instance, _queues) = game(1, "path");
    skip(&mut instance, 0);
    skip(&mut instance, FIRST_WAVE_DELAY_MS);
    let at = instance.members[0].member.gameplay.as_ref().unwrap().player.position.position;
    instance.zombies.as_mut().unwrap().alive[0].position = [at[0] + 100., at[1], at[2]];
    let first = |instance: &Instance| instance.zombies.as_ref().unwrap().alive[0].plan_id;
    skip(&mut instance, SETTLE_MS);
    assert_eq!(first(&instance), 1);
    skip(&mut instance, REPLAN_MS);
    assert_eq!(first(&instance), 1, "no new path without a reason");
    skip(&mut instance, REPLAN_LIMIT_MS);
    assert_eq!(first(&instance), 2);
}

#[tokio::test]
async fn a_zombie_that_stands_still_spawns_again() {
    let (mut instance, _queues) = game(1, "stuck");
    skip(&mut instance, 0);
    skip(&mut instance, FIRST_WAVE_DELAY_MS);
    for _ in 0..20 { skip(&mut instance, 1); }
    let at = instance.members[0].member.gameplay.as_ref().unwrap().player.position.position;
    let zombie = &mut instance.zombies.as_mut().unwrap().alive[0];
    let entity = zombie.entity;
    let far = [at[0] + 50., at[1], at[2]];
    (zombie.position, zombie.anchor.0) = (far, far);
    // Its path leads nowhere.
    zombie.born_at = u64::MAX - SETTLE_MS;
    // The others are only as old as this one time jump, as far as standing still goes.
    for other in instance.zombies.as_mut().unwrap().alive.iter_mut().skip(1) { other.anchor.1 = u64::MAX / 2; }
    skip(&mut instance, STUCK_MS);
    assert!(instance.zombies.as_ref().unwrap().alive.iter().all(|z| z.entity != entity));
    skip(&mut instance, 1);
    assert_eq!(alive(&instance), wave_size(1) as usize, "the wave stays complete");
}

#[tokio::test]
async fn ten_kills_without_dying_give_ten_seconds_of_adrenaline() {
    use crate::game::actions::ProjectileRay;
    let (mut instance, _queues) = game(1, "streak");
    skip(&mut instance, 0);
    skip(&mut instance, FIRST_WAVE_DELAY_MS);
    for _ in 0..20 { skip(&mut instance, 1); }
    let build = crate::build::season3();
    let frame = Message::parse(&fixture!("season3-practice-npc-shot-input")).unwrap();
    let mut action = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().weapon_actions.remove(0);
    let held = instance.members[0].member.gameplay.as_ref().unwrap().player.inventory.held_weapon().unwrap();
    (action.item, action.item_type) = (held.item, held.item_type);
    let conn = instance.members[0].member.conn();
    for kill in 0..STREAK as usize {
        assert!(!instance.zombies.as_ref().unwrap().boosts.contains_key(&conn), "after {kill} kills");
        let zombie = &mut instance.zombies.as_mut().unwrap().alive[kill];
        (zombie.position, zombie.health) = ([100. + kill as f32 * 10., 0., 0.], 1.);
        let (x, entity) = (zombie.position[0], zombie.entity);
        action.rays = vec![ProjectileRay { origin: Some([x, 1.1, 5.]), end: [x, 1.1, 0.1], agents: vec![entity], shot: Some((1, 0)), hits: Vec::new() }];
        let shot = AcceptedShot { action: action.clone(), rounds: 1, bonus: Default::default(), late: None, held: 0 };
        instance.shoot_zombies(0, &shot);
    }
    assert!(instance.zombies.as_ref().unwrap().boosts.contains_key(&conn));
    assert!(instance.members[0].member.gameplay.as_ref().unwrap().hot_shot.is_some());
    skip(&mut instance, 1);
    assert!(instance.members[0].member.gameplay.as_ref().unwrap().hot_shot.unwrap().graph.is_some(), "the effect's script runs");
    skip(&mut instance, BOOST_MS);
    assert!(instance.members[0].member.gameplay.as_ref().unwrap().hot_shot.is_none());
}

#[test]
fn zombie_speeds_are_mixed_and_rise_with_the_wave() {
    let zombie = |seed| Zombie { entity: LOCAL_PLAYER, position: [0.; 3], heading: 0., health: HEALTH, path: Vec::new(), goal: [0.; 3], born_at: 0,
        anchor: ([0.; 3], 0), seed, plan_id: 0, moved_at: 0, planned_at: 0, next_bite_at: 0, bite: None, died_at: None, dot: None, retreating: false, stunned_until: 0, boss: false };
    let mut bands = [0; 4];
    for seed in 0..4000 {
        let pace = zombie(seed).pace(1);
        let band = match pace { p if p == 6. => 3, p if (2. ..=3.).contains(&p) => 0, p if (3. ..=4.).contains(&p) => 1,
            p if (4. ..=5.).contains(&p) => 2, p => panic!("{p}") };
        bands[band] += 1;
        assert!((zombie(seed).pace(6) - pace * 1.5).abs() < 0.001);
    }
    assert!((1880..2120).contains(&bands[0]) && (1100..1300).contains(&bands[1]) && (520..680).contains(&bands[2])
        && (150..250).contains(&bands[3]), "{bands:?}");
    // The first six waves, by zombie number: each has its share of fast ones, and each is faster than the one before.
    let (mut seed, mut last) = (1, 0.);
    for wave in 1..=6 {
        let paces: Vec<f32> = (seed..seed + wave_size(wave)).map(|seed| zombie(seed).pace(1)).collect();
        seed += wave_size(wave);
        let fast = paces.iter().filter(|&&pace| pace >= 4.).count() as f32 / paces.len() as f32;
        assert!((0.14..=0.26).contains(&fast), "wave {wave}: {fast}");
        let average = paces.iter().sum::<f32>() / paces.len() as f32 * (1. + WAVE_SPEEDUP * (wave - 1) as f32);
        println!("wave {wave} average {average:.2}");
        assert!(average > last * 1.04, "wave {wave}: {average} after {last}");
        last = average;
    }
}

#[test]
fn zombies_spawn_where_no_player_looks_and_near_if_they_can() {
    let build_points: Vec<[f32; 3]> = (0..100).map(|x| [x as f32, 0., 0.]).collect();
    let players = [(0, [0.; 3])];
    let mut zombies = Zombies { template: LOCAL_PLAYER, faction: LOCAL_PLAYER, wave: 2, kills: 0, zaps: HashMap::new(), streaks: HashMap::new(),
        boosts: HashMap::new(), waiting: 0, next_wave_at: None, serial: 0, alive: Vec::new(), viewers: HashSet::new(), random: 7,
        started: crate::game::time::now(), insta_kill_until: 0, endless_until: 0, next_refill: 0, nuking: false, power_up_chance: 0, boss_due: None,
        unarmed: HashSet::new(), fortified: HashMap::new() };
    for _ in 0..50 {
        // Hidden: every second metre.
        let at = zombies.spawn_point(&build_points, &players, |at| at[0] as u32 % 2 == 0).unwrap();
        assert!(at[0] as u32 % 2 == 0 && (SPAWN_DISTANCE..=SPAWN_REACH).contains(&at[0]), "{at:?}");
        // Nothing hidden nearby: farther out.
        let at = zombies.spawn_point(&build_points, &players, |at| at[0] > 50.).unwrap();
        assert!(at[0] > 50., "{at:?}");
        assert!(zombies.spawn_point(&build_points, &players, |_| false).unwrap()[0] > SPAWN_REACH);
    }
}

#[tokio::test]
async fn blasts_and_fire_hurt_zombies_and_give_the_kill_to_their_owner() {
    let (mut instance, mut queues) = game(2, "blast");
    skip(&mut instance, 0);
    skip(&mut instance, FIRST_WAVE_DELAY_MS);
    for queue in &mut queues { opcodes(queue); }
    let zombie = &mut instance.zombies.as_mut().unwrap().alive[0];
    zombie.position = [500., 0., 500.];
    let entity = zombie.entity;
    let build = crate::build::season3();
    let (&weapon, &blast) = build.blasts.iter().next().unwrap();
    instance.explode(1, weapon, [500., 0.5, 500.], blast, None, None, None);
    let health = |instance: &Instance| instance.zombies.as_ref().unwrap().alive.iter().find(|z| z.entity == entity).map(|z| z.health).unwrap();
    assert!(health(&instance) < HEALTH, "the blast hurts it");
    assert!(!opcodes(&mut queues[1]).is_empty());
    let before = health(&instance);
    if before > 0. {
        instance.burn_zombies(1, weapon, [500., 0., 500.], 500., 0, 500, 2000, |at| at[0] == 500.);
        skip(&mut instance, 1);
    }
    assert_eq!(health(&instance), 0., "fire finishes it");
    assert_eq!(instance.members[1].member.stats.kills, 1);
}

#[tokio::test]
async fn zombies_back_away_from_an_invisible_player() {
    let (mut instance, _queues) = game(1, "cloak");
    skip(&mut instance, 0);
    skip(&mut instance, FIRST_WAVE_DELAY_MS);
    let at = instance.members[0].member.gameplay.as_ref().unwrap().player.position.position;
    instance.zombies.as_mut().unwrap().alive.truncate(1);
    instance.zombies.as_mut().unwrap().waiting = 0;
    let zombie = &mut instance.zombies.as_mut().unwrap().alive[0];
    zombie.position = [at[0] + 3., at[1], at[2]];
    zombie.born_at = 0;
    let member = &mut instance.members[0].member;
    let now = member.server_clock();
    let player = &mut member.gameplay.as_mut().unwrap().player;
    let suit = Id::from_guid(crate::game::progression::skill_item::ACTIVE_CAMO).unwrap();
    player.inventory.grant_skills(member.build, LOCAL_PLAYER, suit, crate::content::get().faction(4).unwrap().ultimate, &mut member.ids);
    let (item, _) = player.inventory.ability().unwrap();
    let kind = adrenaline(member.build).unwrap();
    player.abilities.status = Some(crate::game::skills::UserStatus { kind, rule: item, item, refill_ms: 0, graph: None,
        remaining_ms: 60_000, until: now + 60_000 });
    let health = player.health;
    let before = flat(instance.zombies.as_ref().unwrap().alive[0].position, at);
    for _ in 0..40 { skip(&mut instance, 100); }
    let after = flat(instance.zombies.as_ref().unwrap().alive[0].position, at);
    assert!(after > before + 1., "{before} -> {after}");
    assert_eq!(instance.members[0].member.gameplay.as_ref().unwrap().player.health, health, "no bites");
}

/// A match of the mode as zombie co-op plays it.
fn zombie_game(players: usize, name: &str) -> (Instance, Vec<Receiver<Outgoing>>) {
    let (mut instance, queues) = game(players, name);
    let mut plan = instance.members[0].member.match_plan().unwrap();
    plan.mode = match_world::zombie_mode(plan.mode);
    plan.rules = plan.mode.rules.as_ref().unwrap();
    let now = crate::game::time::now();
    let mut flow = match_world::Flow::new(plan, now - Duration::from_secs(56));
    flow.tick(now - Duration::from_secs(56), 4);
    flow.tick(now, 4);
    instance.match_flow = Some(flow);
    for seat in &mut instance.members { seat.member.gameplay.as_mut().unwrap().plan = Some(plan); }
    (instance, queues)
}

fn down(instance: &mut Instance, index: usize) {
    instance.members[index].member.gameplay.as_mut().unwrap().player.health = 0.;
}

#[test]
fn zombie_co_op_has_its_own_name() {
    let tdm = crate::build::season3().matchmaking.modes.iter().find(|m| m.key == "tdm").unwrap();
    let mode = match_world::zombie_mode(tdm);
    assert_eq!((mode.name.as_str(), mode.label_version, mode.key.as_str()), ("BattleCat: Zombies", u32::MAX, "tdm"));
    assert!(mode.rules.as_ref().unwrap().zombies);
}

#[tokio::test]
async fn the_match_is_lost_when_every_player_is_down_and_nobody_respawns() {
    let (mut instance, _queues) = zombie_game(2, "defeat");
    skip(&mut instance, 0);
    skip(&mut instance, FIRST_WAVE_DELAY_MS);
    down(&mut instance, 0);
    skip(&mut instance, 100);
    instance.force_respawns();
    for seat in &mut instance.members { seat.member.started -= Duration::from_secs(60); }
    instance.force_respawns();
    assert!(instance.members[0].member.gameplay.as_ref().unwrap().dead(), "no respawn");
    assert!(instance.match_flow.as_ref().unwrap().in_game(), "a teammate still stands");
    down(&mut instance, 1);
    skip(&mut instance, 100);
    let flow = instance.match_flow.as_mut().unwrap();
    flow.tick(crate::game::time::now(), 4);
    assert!(!flow.in_game());
    assert_eq!(flow.winners(), vec![instance.members[0].member.team.unwrap().opponent()]);
}

#[tokio::test]
async fn a_stunned_zombie_neither_walks_nor_bites_and_its_kill_charges_the_ultimate() {
    let (mut instance, _queues) = game(1, "stun");
    skip(&mut instance, 0);
    skip(&mut instance, FIRST_WAVE_DELAY_MS);
    let at = instance.members[0].member.gameplay.as_ref().unwrap().player.position.position;
    let zombies = instance.zombies.as_mut().unwrap();
    zombies.alive.truncate(1);
    zombies.waiting = 0;
    let zombie = &mut zombies.alive[0];
    zombie.position = [at[0] + 1., at[1], at[2]];
    zombie.born_at = 0;
    let entity = zombie.entity;
    let health = instance.members[0].member.gameplay.as_ref().unwrap().player.health;
    instance.stun_zombies(60_000, |_| true);
    for _ in 0..30 { skip(&mut instance, 100); }
    assert_eq!(instance.zombies.as_ref().unwrap().alive[0].position, [at[0] + 1., at[1], at[2]]);
    assert_eq!(instance.members[0].member.gameplay.as_ref().unwrap().player.health, health);
    let member = &mut instance.members[0].member;
    let player = &mut member.gameplay.as_mut().unwrap().player;
    let suit = Id::from_guid(crate::game::progression::skill_item::ACTIVE_CAMO).unwrap();
    player.inventory.grant_skills(member.build, LOCAL_PLAYER, suit, crate::content::get().faction(4).unwrap().ultimate, &mut member.ids);
    let before = player.abilities.ultimate_charge;
    let held = player.inventory.held_weapon().unwrap();
    instance.hurt_zombie(0, entity, held.item_type, at, at, TargetPart::Body, HEALTH, None);
    assert!(instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.ultimate_charge > before);
}

/// Runs to the given wave, killing every zombie of the waves before it.
fn reach_wave(instance: &mut Instance, wave: u32) {
    skip(instance, 0);
    skip(instance, FIRST_WAVE_DELAY_MS);
    while instance.zombies.as_ref().unwrap().wave < wave {
        for _ in 0..40 {
            kill_all(instance);
            skip(instance, 1);
        }
        kill_all(instance);
        skip(instance, DESPAWN_MS);
        skip(instance, WAVE_PAUSE_MS);
    }
    for _ in 0..20 { skip(instance, 1); }
}

fn held(instance: &Instance, index: usize) -> Id {
    instance.members[index].member.gameplay.as_ref().unwrap().player.loadout_contents.as_ref().unwrap().id
}

#[tokio::test]
async fn weapons_improve_every_four_waves_and_the_fifth_brings_a_boss() {
    let (mut instance, _queues) = game(2, "tiers");
    reach_wave(&mut instance, 1);
    let tier = |wave: u32, id: Id| WEAPON_TIERS[((wave - 1) / WEAPON_WAVES) as usize].iter().any(|&guid| Id::from_guid(guid).unwrap() == id);
    assert!(tier(1, held(&instance, 0)) && tier(1, held(&instance, 1)));
    assert!(instance.zombies.as_ref().unwrap().alive.iter().all(|zombie| !zombie.boss && zombie.health == HEALTH));
    reach_wave_from(&mut instance, 5);
    assert!(tier(5, held(&instance, 0)) && tier(5, held(&instance, 1)));
    let zombies = instance.zombies.as_ref().unwrap();
    let bosses: Vec<f32> = zombies.alive.iter().filter(|zombie| zombie.boss).map(|zombie| zombie.health).collect();
    assert_eq!(bosses, [HEALTH * 1.2 * BOSS_HEALTH * 2.]);
    assert!(zombies.alive.iter().filter(|zombie| !zombie.boss).all(|zombie| (zombie.health - HEALTH * 1.2).abs() < 0.01));
}

/// `reach_wave` for a match already under way.
fn reach_wave_from(instance: &mut Instance, wave: u32) {
    while instance.zombies.as_ref().unwrap().wave < wave {
        kill_all(instance);
        instance.zombies.as_mut().unwrap().waiting = 0;
        instance.zombies.as_mut().unwrap().boss_due = None;
        skip(instance, DESPAWN_MS);
        skip(instance, WAVE_PAUSE_MS);
    }
    for _ in 0..20 { skip(instance, 1); }
}

#[tokio::test]
async fn power_ups_work_for_the_team_and_spare_the_boss() {
    let (mut instance, _queues) = game(2, "power");
    reach_wave(&mut instance, 1);
    reach_wave_from(&mut instance, 5);
    let living = alive(&instance) as u32;
    instance.zombie_power_up(1, PowerUp::Nuke);
    assert_eq!(alive(&instance), 1, "only the boss stands");
    assert_eq!(instance.members[1].member.stats.kills, living as i32 - 1);
    let boss = instance.zombies.as_ref().unwrap().alive.iter().find(|zombie| zombie.boss).unwrap();
    let (entity, at, health) = (boss.entity, boss.position, boss.health);
    instance.zombie_power_up(0, PowerUp::InstaKill);
    instance.hurt_zombie(0, entity, Id::NULL, at, at, TargetPart::Body, 1., None);
    assert_eq!(instance.zombies.as_ref().unwrap().alive.iter().find(|zombie| zombie.boss).unwrap().health, health - 1.);
    for _ in 0..3 { skip(&mut instance, 1); }
    let other = instance.zombies.as_ref().unwrap().alive.iter().find(|zombie| !zombie.boss && zombie.died_at.is_none()).map(|zombie| zombie.entity).unwrap();
    instance.hurt_zombie(0, other, Id::NULL, at, at, TargetPart::Body, 1., None);
    assert!(instance.zombies.as_ref().unwrap().alive.iter().find(|zombie| zombie.entity == other).unwrap().died_at.is_some());

    let weapon = instance.members[0].member.gameplay.as_ref().unwrap().player.inventory.held_weapon().unwrap();
    instance.zombie_power_up(0, PowerUp::EndlessMagazine);
    instance.members[0].member.gameplay.as_mut().unwrap().player.inventory.take_rounds(
        crate::content::get().weapon_group(weapon.item_type).unwrap(), 1000);
    skip(&mut instance, REFILL_MS);
    let after = instance.members[0].member.gameplay.as_ref().unwrap().player.inventory.held_weapon().unwrap();
    assert_eq!(after.ammo.clip, after.capacity);
}

#[tokio::test]
async fn the_dead_return_with_the_next_wave() {
    let (mut instance, _queues) = game(2, "revive");
    reach_wave(&mut instance, 1);
    let feet = instance.members[1].member.gameplay.as_ref().unwrap().player.position.position;
    instance.damage_player(1, 1, Id::NULL, PlayerHit { origin: feet, impact: feet, part: TargetPart::Body,
        amount: f32::INFINITY, rewind: 0, melee: false, hard_headed: false });
    assert!(instance.members[1].member.gameplay.as_ref().unwrap().dead());
    reach_wave_from(&mut instance, 2);
    assert!(instance.members[1].member.gameplay.as_ref().unwrap().player.alive());
}

#[tokio::test]
async fn bosses_hit_harder_each_time_and_health_grows_every_ten_waves() {
    assert_eq!([5, 10, 15, 20, 40].map(boss_damage), [35., 50., 75., 75., 75.]);
    let (mut instance, _queues) = game(1, "health");
    let maximum = |instance: &Instance| {
        let player = &instance.members[0].member.gameplay.as_ref().unwrap().player;
        (player.maximum_health(crate::build::season3()), player.health)
    };
    reach_wave(&mut instance, 1);
    let (base, _) = maximum(&instance);
    reach_wave_from(&mut instance, 9);
    assert_eq!(maximum(&instance).0, base);
    reach_wave_from(&mut instance, 10);
    assert_eq!(maximum(&instance), (base + 30., base + 30.));
    reach_wave_from(&mut instance, 20);
    assert_eq!(maximum(&instance).0, base + 60.);
}
