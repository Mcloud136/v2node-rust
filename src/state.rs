use dashmap::DashMap;
use parking_lot::{Mutex, RwLock};
use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserEntry {
    pub uid: i32,
    pub speed_limit: i32,
    pub device_limit: i32,
}

#[derive(Default)]
pub struct UserStore {
    users: DashMap<Uuid, UserEntry>,
}

#[derive(Default)]
pub struct UserDiff {
    pub added: Vec<(Uuid, UserEntry)>,
    pub removed: Vec<(Uuid, UserEntry)>,
    pub modified: Vec<(Uuid, UserEntry)>,
}

impl UserStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, uuid: &Uuid) -> Option<UserEntry> {
        self.users.get(uuid).map(|entry| *entry)
    }

    pub fn len(&self) -> usize {
        self.users.len()
    }

    pub fn apply(&self, users: Vec<(Uuid, UserEntry)>) -> UserDiff {
        let mut incoming: HashMap<Uuid, UserEntry> = users.into_iter().collect();
        let mut diff = UserDiff::default();
        self.users.retain(|uuid, old| match incoming.remove(uuid) {
            None => {
                diff.removed.push((*uuid, *old));
                false
            }
            Some(new) if new != *old => {
                *old = new;
                diff.modified.push((*uuid, new));
                true
            }
            Some(_) => true,
        });
        for (uuid, entry) in incoming {
            self.users.insert(uuid, entry);
            diff.added.push((uuid, entry));
        }
        diff
    }

    pub fn all(&self) -> Vec<(Uuid, UserEntry)> {
        self.users
            .iter()
            .map(|entry| (*entry.key(), *entry.value()))
            .collect()
    }
}

pub struct TrafficStorage {
    pub up: AtomicU64,
    pub down: AtomicU64,
}

impl TrafficStorage {
    fn new() -> Self {
        Self {
            up: AtomicU64::new(0),
            down: AtomicU64::new(0),
        }
    }
}

#[derive(Default)]
pub struct TrafficCounters {
    counters: DashMap<Uuid, Arc<TrafficStorage>>,
}

impl TrafficCounters {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn storage(&self, uuid: Uuid) -> Arc<TrafficStorage> {
        self.counters
            .entry(uuid)
            .or_insert_with(|| Arc::new(TrafficStorage::new()))
            .value()
            .clone()
    }

    pub fn restore(&self, uuid: Uuid, up: u64, down: u64) {
        let storage = self.storage(uuid);
        storage.up.fetch_add(up, Ordering::Relaxed);
        storage.down.fetch_add(down, Ordering::Relaxed);
    }

    pub fn take(&self, uuid: &Uuid) -> (u64, u64) {
        if let Some(storage) = self.counters.get(uuid) {
            let up = storage.up.swap(0, Ordering::Relaxed);
            let down = storage.down.swap(0, Ordering::Relaxed);
            (up, down)
        } else {
            (0, 0)
        }
    }

    pub fn remove(&self, uuid: &Uuid) {
        self.counters.remove(uuid);
    }

    /// Drain every counter with a per-entry swap and return only non-zero
    /// entries. Safe to call concurrently with `storage()` writers: an
    /// increment lands either before the swap (included here) or after it
    /// (kept for the next take). Never panics.
    pub fn take_all(&self) -> Vec<(Uuid, u64, u64)> {
        let mut drained = Vec::with_capacity(self.counters.len());
        for entry in self.counters.iter() {
            let up = entry.value().up.swap(0, Ordering::Relaxed);
            let down = entry.value().down.swap(0, Ordering::Relaxed);
            if up > 0 || down > 0 {
                drained.push((*entry.key(), up, down));
            }
        }
        drained
    }
}

pub struct RateBucket {
    rate: f64,
    capacity: f64,
    state: Mutex<BucketState>,
}

struct BucketState {
    tokens: f64,
    last: Instant,
}

impl RateBucket {
    pub fn new(bytes_per_second: u64) -> Self {
        let rate = bytes_per_second as f64;
        let capacity = rate.max(65536.0);
        Self {
            rate,
            capacity,
            state: Mutex::new(BucketState {
                tokens: capacity,
                last: Instant::now(),
            }),
        }
    }

    pub async fn acquire(&self, bytes: usize) {
        if self.rate <= 0.0 || bytes == 0 {
            return;
        }
        let mut remaining = bytes as f64;
        while remaining > 0.0 {
            let needed = remaining.min(self.capacity);
            loop {
                let wait = {
                    let mut state = self.state.lock();
                    let now = Instant::now();
                    let elapsed = now.duration_since(state.last).as_secs_f64();
                    state.tokens = (state.tokens + elapsed * self.rate).min(self.capacity);
                    state.last = now;
                    if state.tokens >= needed {
                        state.tokens -= needed;
                        break;
                    }
                    (needed - state.tokens) / self.rate
                };
                sleep(Duration::from_secs_f64(wait.min(1.0))).await;
            }
            remaining -= needed;
        }
    }
}

#[derive(Default)]
pub struct Limiter {
    buckets: DashMap<Uuid, Arc<RateBucket>>,
    online: DashMap<Uuid, DashMap<IpAddr, i32>>,
    old_online: Mutex<HashMap<IpAddr, i32>>,
    alive: RwLock<HashMap<i32, i32>>,
    register_locks: DashMap<Uuid, Arc<Mutex<()>>>,
}

impl Limiter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update_alive(&self, alive: HashMap<i32, i32>) {
        *self.alive.write() = alive;
    }

    pub fn check_and_register(&self, uuid: Uuid, uid: i32, ip: IpAddr, device_limit: i32) -> bool {
        let lock = self
            .register_locks
            .entry(uuid)
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .value()
            .clone();
        let _guard = lock.lock();
        let alive = self.alive.read().get(&uid).copied().unwrap_or(0);
        let ips = self.online.entry(uuid).or_default();
        if ips.contains_key(&ip) {
            return true;
        }
        let from_previous_window = {
            let mut old = self.old_online.lock();
            if old.get(&ip) == Some(&uid) {
                old.remove(&ip);
                true
            } else {
                false
            }
        };
        if !from_previous_window && device_limit > 0 && alive >= device_limit {
            return false;
        }
        ips.insert(ip, uid);
        true
    }

    pub fn bucket_for(&self, uuid: Uuid, speed_limit: i32) -> Option<Arc<RateBucket>> {
        if speed_limit <= 0 {
            return None;
        }
        let rate = speed_limit as u64 * 1_000_000 / 8;
        Some(
            self.buckets
                .entry(uuid)
                .or_insert_with(|| Arc::new(RateBucket::new(rate)))
                .value()
                .clone(),
        )
    }

    pub fn reset_bucket(&self, uuid: &Uuid) {
        self.buckets.remove(uuid);
    }

    pub fn remove_user(&self, uuid: &Uuid) {
        self.buckets.remove(uuid);
        self.online.remove(uuid);
        self.register_locks.remove(uuid);
    }

    pub fn take_online(&self) -> Vec<(Uuid, Vec<IpAddr>)> {
        let mut result = Vec::new();
        let mut previous = HashMap::new();
        let uuids: Vec<Uuid> = self.online.iter().map(|entry| *entry.key()).collect();
        for uuid in uuids {
            let lock = self
                .register_locks
                .entry(uuid)
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .value()
                .clone();
            let _guard = lock.lock();
            let ips = {
                let Some(entry) = self.online.get(&uuid) else {
                    continue;
                };
                let ips: Vec<IpAddr> = entry.iter().map(|ip| *ip.key()).collect();
                for ip in &ips {
                    if let Some(uid) = entry.get(ip) {
                        previous.insert(*ip, *uid);
                    }
                }
                entry.clear();
                ips
            };
            if ips.is_empty() {
                self.online.remove_if(&uuid, |_, online| online.is_empty());
            } else {
                result.push((uuid, ips));
            }
        }
        *self.old_online.lock() = previous;
        result
    }
}

struct LinkEntry {
    token: CancellationToken,
    client_ip: Option<IpAddr>,
}

#[derive(Default)]
pub struct LinkManager {
    next_id: AtomicU64,
    links: DashMap<Uuid, DashMap<u64, LinkEntry>>,
}

impl LinkManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        self: &Arc<Self>,
        uuid: Uuid,
        token: CancellationToken,
        client_ip: Option<IpAddr>,
    ) -> LinkRegistration {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.links
            .entry(uuid)
            .or_default()
            .insert(id, LinkEntry { token, client_ip });
        LinkRegistration {
            links: self.clone(),
            uuid,
            id,
        }
    }

    fn unregister(&self, uuid: Uuid, id: u64) {
        if let Some(user_links) = self.links.get(&uuid) {
            user_links.remove(&id);
        }
    }

    pub fn close_user(&self, uuid: &Uuid) {
        if let Some((_, user_links)) = self.links.remove(uuid) {
            for entry in user_links.iter() {
                entry.value().token.cancel();
            }
        }
    }

    pub fn close_all(&self) {
        for user_links in self.links.iter() {
            for entry in user_links.value().iter() {
                entry.value().token.cancel();
            }
        }
    }

    pub fn active_online(&self) -> HashMap<Uuid, Vec<IpAddr>> {
        let mut result = HashMap::new();
        for user_links in self.links.iter() {
            let mut ips = Vec::new();
            for entry in user_links.value().iter() {
                let Some(ip) = entry.value().client_ip else {
                    continue;
                };
                if !ips.contains(&ip) {
                    ips.push(ip);
                }
            }
            if !ips.is_empty() {
                result.insert(*user_links.key(), ips);
            }
        }
        result
    }

    pub fn has_ip(&self, uuid: Uuid, ip: IpAddr) -> bool {
        self.links
            .get(&uuid)
            .map(|links| {
                links
                    .iter()
                    .any(|entry| entry.value().client_ip == Some(ip))
            })
            .unwrap_or(false)
    }
}

pub struct LinkRegistration {
    links: Arc<LinkManager>,
    uuid: Uuid,
    id: u64,
}

impl Drop for LinkRegistration {
    fn drop(&mut self) {
        self.links.unregister(self.uuid, self.id);
    }
}

pub struct NodeState {
    pub users: Arc<UserStore>,
    pub counters: Arc<TrafficCounters>,
    pub limiter: Arc<Limiter>,
    pub links: Arc<LinkManager>,
    pub multipath: Arc<crate::multipath::MultipathManager>,
}

impl NodeState {
    pub fn new() -> Self {
        Self {
            users: Arc::new(UserStore::new()),
            counters: Arc::new(TrafficCounters::new()),
            limiter: Arc::new(Limiter::new()),
            links: Arc::new(LinkManager::new()),
            multipath: Arc::new(crate::multipath::MultipathManager::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_store_diff_add_modify_remove() {
        let store = UserStore::new();
        let uuid = Uuid::new_v4();
        let entry = UserEntry {
            uid: 1,
            speed_limit: 100,
            device_limit: 2,
        };
        let diff = store.apply(vec![(uuid, entry)]);
        assert_eq!(diff.added.len(), 1);
        assert_eq!(store.len(), 1);
        let modified = UserEntry {
            speed_limit: 200,
            ..entry
        };
        let diff = store.apply(vec![(uuid, modified)]);
        assert_eq!(diff.modified.len(), 1);
        let diff = store.apply(Vec::new());
        assert_eq!(diff.removed.len(), 1);
        assert_eq!(store.len(), 0);
    }

    #[tokio::test]
    async fn rate_bucket_allows_small_bursts() {
        let bucket = RateBucket::new(1_000_000);
        bucket.acquire(1024).await;
    }

    #[test]
    fn active_online_reports_open_link_ips() {
        let links = Arc::new(LinkManager::new());
        let uuid = Uuid::new_v4();
        let ip: IpAddr = "203.0.113.7".parse().unwrap();
        let registration = links.register(uuid, CancellationToken::new(), Some(ip));
        let online = links.active_online();
        assert_eq!(online.get(&uuid), Some(&vec![ip]));
        drop(registration);
        assert!(links.active_online().is_empty());
    }

    #[test]
    fn active_online_skips_unreported_links() {
        let links = Arc::new(LinkManager::new());
        let uuid = Uuid::new_v4();
        let registration = links.register(uuid, CancellationToken::new(), None);
        assert!(links.active_online().is_empty());
        drop(registration);
    }

    #[test]
    fn take_online_removes_empty_entries() {
        let limiter = Limiter::new();
        let uuid = Uuid::new_v4();
        assert!(limiter.check_and_register(uuid, 1, "203.0.113.7".parse().unwrap(), 0));
        assert_eq!(limiter.take_online().len(), 1);
        assert!(limiter.take_online().is_empty());
        assert!(limiter.online.is_empty());
    }

    #[test]
    fn close_user_removes_link_entry() {
        let links = Arc::new(LinkManager::new());
        let uuid = Uuid::new_v4();
        let ip: IpAddr = "203.0.113.7".parse().unwrap();
        let registration = links.register(uuid, CancellationToken::new(), Some(ip));
        assert!(links.has_ip(uuid, ip));
        links.close_user(&uuid);
        assert!(links.links.is_empty());
        assert!(links.active_online().is_empty());
        drop(registration);
    }

    #[test]
    fn limiter_rejects_new_ip_over_device_limit() {
        let limiter = Limiter::new();
        let uuid = Uuid::new_v4();
        let mut alive = HashMap::new();
        alive.insert(1, 2);
        limiter.update_alive(alive);
        assert!(!limiter.check_and_register(uuid, 1, "203.0.113.7".parse().unwrap(), 2));
        assert!(limiter.check_and_register(uuid, 1, "203.0.113.7".parse().unwrap(), 3));
    }

    #[test]
    fn traffic_counters_take_all_drains_each_entry() {
        let counters = TrafficCounters::new();
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        let empty = Uuid::new_v4();
        counters.restore(first, 10, 20);
        counters.restore(second, 1, 2);
        let _ = counters.storage(empty);
        let mut drained = counters.take_all();
        drained.sort_by_key(|(uuid, _, _)| *uuid);
        let expected = {
            let mut value = vec![(first, 10, 20), (second, 1, 2)];
            value.sort_by_key(|(uuid, _, _)| *uuid);
            value
        };
        assert_eq!(drained, expected);
        // Every counter is zeroed, and zero entries are not reported.
        assert!(counters.take_all().is_empty());
        assert_eq!(counters.take(&first), (0, 0));
        assert_eq!(counters.take(&second), (0, 0));
    }

    #[test]
    fn link_manager_matches_active_ip_per_user() {
        let links = Arc::new(LinkManager::new());
        let uuid = Uuid::new_v4();
        let other = Uuid::new_v4();
        let ip: IpAddr = "203.0.113.7".parse().unwrap();
        let other_ip: IpAddr = "203.0.113.8".parse().unwrap();
        let registration = links.register(uuid, CancellationToken::new(), Some(ip));
        assert!(links.has_ip(uuid, ip));
        assert!(!links.has_ip(uuid, other_ip));
        assert!(!links.has_ip(other, ip));
        drop(registration);
        assert!(!links.has_ip(uuid, ip));
    }
}
