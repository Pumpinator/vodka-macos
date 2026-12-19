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
    let balanced = balanced_replay();
    if !balanced && std::env::var("LARP_MACOS_HITCH_REPLAY").as_deref() != Ok("1") {
        hitches.clear();
    }
    if workers == 0 || (!six_targets && !balanced && hitches.is_empty()) {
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
            // Read optional hints here so the title never waits for another file.
            let slow = if balanced { created::slow_draws() } else { HashSet::new() };
            if !six_targets && hitches.is_empty() && slow.is_empty() {
                return;
            }
            let draws = recover(missing, workers.min(24) * 8, &hitches, &slow, six_targets, stop);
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

fn recover(
    mut missing: HashSet<String>,
    limit: usize,
    hitches: &HashSet<String>,
    slow: &HashSet<String>,
    six_targets: bool,
    stop: impl Fn() -> bool,
) -> Recovered {
    let mut stalled = VecDeque::new();
    let mut measured = VecDeque::new();
    let mut recent = VecDeque::new();
    let mut companions = VecDeque::new();
    let mut last_was_recent = false;
    let mut records = VecDeque::new();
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
        // A streaming batch can stall on consecutive draws. The first
        // wait may be too short to enter the hitch file. Prefer its exact
        // state over newer unrelated draws, even if the hitch is live now.
        if previous && hitches.contains(&key) && let Some(draw) = recent.pop_front() {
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
                // Three-target materials can freeze on first use. Never infer
                // a multi-target permutation from a shader family or neighbor.
                1 | 3 if slow.contains(&key) => &mut measured,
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
    // Spend at most two of eight recovery slots per worker on disk
    // priority. Leave the rest for live pairs and optional six-target draws.
    measured.extend(companions);
    measured.extend(recent);
    let mut selected = prioritize(stalled, measured, limit / 8);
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
        let priority = matches!(state.targets.NumRenderTargets, 1 | 3);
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
    fn priority_is_bounded_and_keeps_recent_draws_when_history_is_full() {
        let stalls = VecDeque::from([1, 2, 3, 4, 5]);
        let recent = VecDeque::from([6, 7, 8, 9, 10]);
        assert_eq!(prioritize(stalls.clone(), recent.clone(), 2), [1, 2, 6, 7]);
        assert_eq!(prioritize(stalls.clone(), VecDeque::from([6]), 2), [1, 2, 3, 6]);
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
        let slow = created::slow_draws();
        let draws = recover(history.clone(), 120, &hitches, &slow, false, || false);
        let keys: Vec<_> = draws.priority.iter().map(Pending::key).collect();
        println!("priority={keys:?} ms={}", start.elapsed().as_millis());
        assert!(draws.spare.is_empty());
        assert!(keys.len() <= 30);
        assert_eq!(keys.iter().collect::<HashSet<_>>().len(), keys.len());
        assert!(keys.iter().all(|k| history.contains(*k)));
        assert!(keys.iter().skip_while(|k| hitches.contains(**k)).all(|k| !hitches.contains(*k)));
        for key in expected.split(',') {
            assert!(keys.contains(&key), "missing {key}");
        }
        assert!(recover(history, 120, &hitches, &slow, false, || true).priority.is_empty());
    }

    #[test]
    #[ignore = "requires a cloned cache with prior single and three-target draws"]
    fn balanced_replay_requires_exact_drawn_keys() {
        let dir = std::path::PathBuf::from(std::env::var_os("VODKA_REPLAY_DIR").unwrap());
        crate::pipeline::blobs::use_pipeline_cache(dir);
        let history = created::drawn();
        let mut states = created::ReplayStates::default();
        let mut matches = HashMap::new();
        created::visit(|record| {
            if !matches!(record.shaders.as_slice(), [("mesh", _), ("pixel", _)]) {
                return true;
            }
            let key = states.key(&record);
            if history.contains(&key)
                && let Some(g) = record.graphics()
                && g.is_depth_tested_geometry()
                && matches!(g.targets.NumRenderTargets, 1 | 3)
            {
                matches.entry(g.targets.NumRenderTargets).or_insert(key);
            }
            matches.len() < 2
        });
        let slow = HashSet::from([matches[&1].clone(), matches[&3].clone()]);
        let empty = HashSet::new();
        let draws = recover(history.clone(), 120, &empty, &slow, false, || false);
        let keys: HashSet<_> = draws.priority.iter().map(|p| p.key().to_owned()).collect();
        assert_eq!(keys, slow);
        assert!(draws.spare.is_empty());
        let mut missing = history;
        missing.remove(&matches[&3]);
        let next = recover(missing, 120, &empty, &slow, false, || false);
        assert_eq!(next.priority.len(), 1);
        assert_eq!(next.priority[0].key(), matches[&1]);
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
        let draws = recover(missing.clone(), 128, &HashSet::new(), &HashSet::new(), true, || false).spare;
        let keys: HashSet<_> = draws.iter().map(Pending::key).collect();
        println!(
            "known={} recovered={keys:?} ms={}",
            missing.len(),
            start.elapsed().as_millis()
        );
        assert_eq!(keys, expected.split(',').collect());
        assert_eq!(keys.len(), draws.len());
        assert!(recover(missing, 128, &HashSet::new(), &HashSet::new(), true, || true).spare.is_empty());
    }
}
