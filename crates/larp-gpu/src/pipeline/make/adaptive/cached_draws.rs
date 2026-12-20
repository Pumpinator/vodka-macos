//! Some materials arrive only when the player enters an area. Their exact
//! previous draws can exist on disk even when neither shader is live yet.
use super::*;
use crate::pipeline::created;
use std::sync::mpsc::{Receiver, sync_channel};

#[derive(Default)]
pub(super) struct Recovered {
    pub priority: Vec<Pending>,
    pub spare: Vec<Pending>,
}

pub(super) fn start(workers: usize, mut hitches: HashSet<String>) -> Option<Receiver<Recovered>> {
    let six_targets = std::env::var("LARP_MACOS_CACHED_DRAWS").as_deref() == Ok("1");
    let mode = std::env::var("LARP_MACOS_HITCH_REPLAY");
    let depth = mode.as_deref() == Ok("depth") && !hitches.is_empty();
    if !depth && mode.as_deref() != Ok("1") {
        hitches.clear();
    }
    if workers == 0 || (!six_targets && hitches.is_empty()) {
        return None;
    }
    let missing: HashSet<_> = {
        let shared = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        let map = shared.as_ref()?;
        prior_draws()
            .iter()
            .filter(|k| !map.contains_key(*k))
            .cloned()
            .collect()
    };
    if missing.is_empty() {
        return None;
    }
    let (tx, rx) = sync_channel(1);
    std::thread::Builder::new()
        .name("larp-draw-reader".into())
        .spawn(move || {
            use windows::Win32::System::Threading::{
                GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
            };
            // SAFETY: lower only this reader's priority.
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            let began = Instant::now();
            let stop = || {
                began.elapsed() >= Duration::from_secs(3)
                    || LOADING_TAIL.get().is_some()
                    || crate::rt::MAC_DXR_STARTED.load(Ordering::Relaxed)
            };
            let draws = recover(
                missing,
                workers.min(24) * 8,
                &hitches,
                six_targets,
                depth,
                stop,
            );
            if !stop() {
                let _ = tx.send(draws);
            }
        })
        .ok()?;
    Some(rx)
}

// Reserve one slot per worker for the newest exact draws. In a long
// history the hitch list alone can exceed the entire priority budget.
fn prioritize<T>(mut stalls: VecDeque<T>, recent: VecDeque<T>, workers: usize) -> VecDeque<T> {
    let limit = 2 * workers;
    stalls.truncate(limit - workers.min(recent.len()));
    stalls.extend(recent.into_iter().take(limit - stalls.len()));
    stalls
}

// A streamed depth draw may stall again despite being in the hitch file:
// its shader pair was logged with a different graphics state. Try only
// the most common recorded depth-stall state against a bounded tail of
// actual pairs. Never submit a guess: require the full prior draw key here
// and check it again after resolving the containers below.
#[derive(Default)]
struct DepthHistory {
    pairs: VecDeque<Vec<(&'static str, String)>>,
    samples: HashMap<String, (usize, Arc<GraphicsState>)>,
    seen: HashSet<String>,
}

impl DepthHistory {
    fn observe(&mut self, record: &created::Listed, key: &str, hitch: bool) {
        if self.pairs.len() == 16384 {
            self.pairs.pop_front();
        }
        self.pairs.push_back(record.shaders.clone());
        if hitch
            && self.seen.len() < 128
            && !self.seen.contains(key)
            && let Some(state) = record.graphics()
        {
            self.sample(key, state);
        }
    }

    fn sample(&mut self, key: &str, state: Arc<GraphicsState>) {
        // Exact multi-target hints must not consume the single-target sample budget.
        if single_target(&state) && self.seen.insert(key.to_owned()) {
            self.samples
                .entry(state.describe().to_owned())
                .or_insert((0, state))
                .0 += 1;
        }
    }

    fn common(&self) -> Option<&Arc<GraphicsState>> {
        self.samples
            .iter()
            .filter(|(_, (n, _))| *n >= 2)
            .max_by_key(|(desc, (n, _))| (*n, *desc))
            .map(|(_, (_, state))| state)
    }
}

// Pairs arrive newest first. Keep looking for an older stall even
// when more recent ordinary draws already fill the restoration budget.
fn depth_matches<T>(
    pairs: impl Iterator<Item = (bool, T)>,
    slots: usize,
) -> (VecDeque<T>, VecDeque<T>) {
    let mut stalls = VecDeque::new();
    let mut recent = VecDeque::new();
    if slots == 0 {
        return (stalls, recent);
    }
    for (hitch, draw) in pairs {
        if hitch {
            stalls.push_back(draw);
            if stalls.len() == slots {
                break;
            }
        } else if recent.len() < slots {
            recent.push_back(draw);
        }
    }
    recent.truncate(slots - stalls.len());
    (stalls, recent)
}

fn recover(
    mut missing: HashSet<String>,
    limit: usize,
    hitches: &HashSet<String>,
    six_targets: bool,
    depth: bool,
    stop: impl Fn() -> bool,
) -> Recovered {
    let mut stalled = VecDeque::new();
    let mut three_target = VecDeque::new();
    let mut recent = VecDeque::new();
    let mut companions = VecDeque::new();
    let mut last_was_recent = false;
    let mut records = VecDeque::new();
    let mut history = DepthHistory::default();
    let mut states = created::ReplayStates::default();
    // The append-only creation log ends with the later streaming batches.
    // Keep its newest matches, independent of hash map iteration order.
    created::visit(|record| {
        if stop() {
            return false;
        }
        let previous = std::mem::take(&mut last_was_recent);
        if !matches!(record.shaders.as_slice(), [("mesh", _), ("pixel", _)]) {
            return true;
        }
        let key = states.key(&record);
        if depth {
            history.observe(&record, &key, hitches.contains(&key));
        }
        // A streaming batch can stall on consecutive draws. The first
        // wait may be too short to enter the hitch file. Prefer its exact
        // state over newer unrelated draws, even if the hitch is live now.
        if previous
            && hitches.contains(&key)
            && let Some(draw) = recent.pop_front()
        {
            companions.push_front(draw);
            companions.truncate(limit);
        }
        if missing.contains(&key)
            && let Some(state) = record.graphics()
            && state.is_depth_tested_geometry()
        {
            // A single frame can block on several states even if only one
            // wait crossed the recording threshold. Keep recent exact draws
            // behind recorded stalls, never ahead of them.
            let bucket = match state.targets.NumRenderTargets {
                1 if hitches.contains(&key) => &mut stalled,
                // Only a complete creation record with both a prior draw
                // and a successful slow compile qualifies. Never synthesize
                // a multi-target state from a different shader pair.
                3 if depth && hitches.contains(&key) => &mut three_target,
                1 if !hitches.is_empty() => {
                    last_was_recent = true;
                    &mut recent
                }
                6 if six_targets => &mut records,
                _ => return true,
            };
            missing.remove(&key);
            bucket.push_front((key, state, record.shaders));
            bucket.truncate(limit);
        }
        !missing.is_empty()
    });
    drop(states);
    if !missing.is_empty()
        && let Some(state) = history.common().cloned()
    {
        let matches = history
            .pairs
            .into_iter()
            .rev()
            .map_while(|pair| {
                if stop() || missing.is_empty() {
                    return None;
                }
                let key = key_of(
                    pair.iter().map(|(stage, id)| (*stage, id.as_str())),
                    Some(&state),
                );
                Some(
                    missing
                        .remove(&key)
                        .then(|| (hitches.contains(&key), (key, state.clone(), pair))),
                )
            })
            .flatten();
        let (mut restored, mut other) = depth_matches(matches, limit / 8);
        restored.append(&mut stalled);
        stalled = restored;
        other.append(&mut companions);
        companions = other;
    }
    // Spend at most two of eight recovery slots per worker on disk
    // priority. Leave the rest for live pairs and optional six-target draws.
    // Reserve at most two existing stall slots, newest first. The
    // companion reservation and overall reader budget stay unchanged.
    for draw in three_target.into_iter().take((limit / 8).min(2)).rev() {
        stalled.push_front(draw);
    }
    companions.extend(recent);
    let mut selected = prioritize(stalled, companions, limit / 8);
    selected.extend(records.into_iter().take(limit - selected.len()));
    let records = selected;
    let wanted = records
        .iter()
        .flat_map(|(_, _, pair)| pair.iter().map(|(_, id)| id.clone()))
        .collect();
    let mut stored = created::selected_containers_until(&wanted, &stop);
    let mut draws = Recovered::default();
    for (key, state, pair) in records {
        if stop() {
            break;
        }
        if !pair.iter().all(|(_, id)| stored.contains_key(id)) {
            continue;
        }
        let shaders: Vec<_> = pair
            .into_iter()
            .map(|(stage, id)| stored.get_mut(&id).unwrap().resolve(stage))
            .collect();
        if shaders[0].stage != "mesh" || shaders[1].stage != "pixel" {
            continue;
        }
        let priority = record_depth_stall(&state, depth);
        let p = Pending::new(shaders, Some(state));
        if p.key() == key && eligible(&p) {
            if priority {
                draws.priority.push(p);
            } else {
                draws.spare.push(p);
            }
        }
    }
    draws
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depth_matches_reserve_stalls_and_keep_newest_first() {
        let pairs = || (0..9).rev().map(|id| (id == 2 || id == 4, id));
        let (stalls, recent) = depth_matches(pairs(), 3);
        assert_eq!(stalls, [4, 2]);
        assert_eq!(recent, [8]);
        assert_eq!(depth_matches(pairs(), 1).0, [4]);
        assert!(depth_matches(pairs(), 0).0.is_empty());
    }

    #[test]
    #[ignore = "requires a cloned pipeline cache and recorded depth stalls"]
    fn replay_depth_stalls() {
        let dir = std::path::PathBuf::from(std::env::var_os("VODKA_REPLAY_DIR").unwrap());
        crate::pipeline::blobs::use_pipeline_cache(dir);
        let history = created::drawn();
        let hitches = created::hitches();
        let expected = std::env::var("VODKA_REPLAY_EXPECT").unwrap();
        let start = Instant::now();
        let draws = recover(history.clone(), 144, &hitches, false, true, || {
            start.elapsed().as_secs() >= 3
        });
        let keys: HashSet<_> = draws.priority.iter().map(Pending::key).collect();
        assert!(draws.spare.is_empty());
        assert_eq!(keys.len(), draws.priority.len());
        assert!(keys.len() <= 36 && keys.iter().all(|key| history.contains(*key)));
        for key in expected.split(',') {
            assert!(keys.contains(key), "missing {key}");
        }
        println!(
            "recovered {} exact depth states in {} ms",
            keys.len(),
            start.elapsed().as_millis()
        );
        assert!(
            recover(history, 144, &hitches, false, true, || true)
                .priority
                .is_empty()
        );
    }

    #[test]
    fn depth_samples_ignore_multi_target_hints() {
        let mut history = DepthHistory::default();
        let mut g = GraphicsState::default();
        let format = [16u32, 55];
        // SAFETY: the depth format subobject is its type and one u32.
        assert!(unsafe { g.read(16, format.as_ptr().cast()) });
        g.targets.NumRenderTargets = 3;
        let mut state = Arc::new(g);
        for i in 0..128 {
            history.sample(&i.to_string(), state.clone());
        }
        assert!(history.seen.is_empty());
        Arc::get_mut(&mut state).unwrap().targets.NumRenderTargets = 1;
        history.sample("one", state.clone());
        history.sample("one", state.clone());
        assert!(history.common().is_none());
        history.sample("two", state.clone());
        assert!(Arc::ptr_eq(history.common().unwrap(), &state));
    }

    #[test]
    #[ignore = "requires a cloned cache with a recorded three-target depth stall"]
    fn replay_exact_three_target_stall() {
        let dir = std::path::PathBuf::from(std::env::var_os("VODKA_REPLAY_DIR").unwrap());
        crate::pipeline::blobs::use_pipeline_cache(dir);
        let mut history = created::drawn();
        let hitches = created::hitches();
        let key = std::env::var("VODKA_REPLAY_THREE").unwrap();
        assert!(history.contains(&key) && hitches.contains(&key));
        let start = Instant::now();
        let draws = recover(history.clone(), 144, &hitches, false, true, || {
            start.elapsed().as_secs() >= 3
        });
        let three: Vec<_> = draws
            .priority
            .iter()
            .filter(|p| {
                p.graphics
                    .as_ref()
                    .is_some_and(|g| g.targets.NumRenderTargets == 3)
            })
            .map(Pending::key)
            .collect();
        assert!(three.contains(&key.as_str()) && three.len() <= 2);
        assert!(draws.spare.is_empty() && draws.priority.len() <= 36);
        println!(
            "recovered exact three-target stall in {} ms",
            start.elapsed().as_millis()
        );
        let absent = |draws: Recovered| {
            assert!(
                draws
                    .priority
                    .iter()
                    .chain(&draws.spare)
                    .all(|p| p.key() != key.as_str())
            );
        };
        absent(recover(history.clone(), 144, &hitches, true, false, || {
            false
        }));
        let mut without = hitches.clone();
        without.remove(&key);
        absent(recover(history.clone(), 144, &without, true, true, || {
            false
        }));
        history.remove(&key);
        absent(recover(history, 144, &hitches, true, true, || false));
    }

    #[test]
    fn priority_is_bounded_and_keeps_recent_draws_when_history_is_full() {
        let stalls = VecDeque::from([1, 2, 3, 4, 5]);
        let recent = VecDeque::from([6, 7, 8, 9, 10]);
        assert_eq!(prioritize(stalls.clone(), recent.clone(), 2), [1, 2, 6, 7]);
        assert_eq!(
            prioritize(stalls.clone(), VecDeque::from([6]), 2),
            [1, 2, 3, 6]
        );
        assert_eq!(prioritize(VecDeque::new(), recent.clone(), 2), [6, 7, 8, 9]);
        assert!(prioritize(stalls, recent, 0).is_empty());
    }

    #[test]
    #[ignore = "requires a cloned pre-launch cache with recorded single-target stalls"]
    fn replay_hitch_draws() {
        let dir = std::path::PathBuf::from(std::env::var_os("VODKA_REPLAY_DIR").unwrap());
        crate::pipeline::blobs::use_pipeline_cache(dir);
        let hitches = created::hitches();
        assert!(!hitches.is_empty());
        let expected = std::env::var("VODKA_REPLAY_EXPECT").unwrap();
        let history = created::drawn();
        let start = Instant::now();
        let draws = recover(history.clone(), 120, &hitches, false, false, || false);
        let keys: Vec<_> = draws.priority.iter().map(Pending::key).collect();
        println!("priority={keys:?} ms={}", start.elapsed().as_millis());
        assert!(draws.spare.is_empty());
        assert!(keys.len() <= 30);
        assert_eq!(keys.iter().collect::<HashSet<_>>().len(), keys.len());
        assert!(keys.iter().all(|k| history.contains(*k)));
        assert!(
            keys.iter()
                .skip_while(|k| hitches.contains(**k))
                .all(|k| !hitches.contains(*k))
        );
        for key in expected.split(',') {
            assert!(keys.contains(&key), "missing {key}");
        }
        assert!(
            recover(history, 120, &hitches, false, false, || true)
                .priority
                .is_empty()
        );
    }

    #[test]
    #[ignore = "needs a pre-launch pipeline cache and recorded stall keys"]
    fn replay_cached_draws() {
        let dir = std::path::PathBuf::from(std::env::var_os("VODKA_REPLAY_DIR").unwrap());
        crate::pipeline::blobs::use_pipeline_cache(dir);
        let history = created::drawn();
        let stalls = std::env::var("VODKA_REPLAY_STALLS").unwrap();
        let expected = std::env::var("VODKA_REPLAY_EXPECT").unwrap();
        let mut missing = HashSet::new();
        for k in stalls.split(',') {
            if history.contains(k) {
                missing.insert(k.to_owned());
            }
        }
        assert!(!missing.is_empty());
        let start = Instant::now();
        let draws = recover(missing.clone(), 128, &HashSet::new(), true, false, || false).spare;
        let keys: HashSet<_> = draws.iter().map(Pending::key).collect();
        println!(
            "known={} recovered={keys:?} ms={}",
            missing.len(),
            start.elapsed().as_millis()
        );
        assert_eq!(keys, expected.split(',').collect());
        assert_eq!(keys.len(), draws.len());
        assert!(
            recover(missing, 128, &HashSet::new(), true, false, || true)
                .spare
                .is_empty()
        );
    }
}
