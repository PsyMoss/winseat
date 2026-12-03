//! Device pool (API.md "Device pool"): virtual devices only (`vmouse-N`, `vkbd-N`). Leases
//! expire [`LEASE_TTL`] after the last claim/heartbeat. Routing is a no-op for now: input calls
//! only check that a given `device_id` is bound to the app. Methods take `now` for tests.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use serde_json::{Value, json};

pub const LEASE_TTL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Mouse,
    Keyboard,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Mouse => "mouse",
            Kind::Keyboard => "keyboard",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        match s.to_ascii_lowercase().as_str() {
            "mouse" => Some(Kind::Mouse),
            "keyboard" | "kbd" => Some(Kind::Keyboard),
            _ => None,
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            Kind::Mouse => "vmouse-",
            Kind::Keyboard => "vkbd-",
        }
    }
}

struct Device {
    id: String,
    kind: Kind,
    lease: Option<String>,
    bound_app: Option<String>,
}

struct Lease {
    device_id: String,
    agent: String,
    expires: Instant,
}

pub struct DevicePool {
    devices: Vec<Device>,
    leases: BTreeMap<String, Lease>,
    next_lease: u64,
}

impl DevicePool {
    /// A pool with one free virtual mouse and one free virtual keyboard; more are created on demand.
    pub fn new() -> Self {
        let mut p = DevicePool { devices: Vec::new(), leases: BTreeMap::new(), next_lease: 1 };
        p.add_virtual(Kind::Mouse);
        p.add_virtual(Kind::Keyboard);
        p
    }

    fn add_virtual(&mut self, kind: Kind) -> usize {
        let n = self.devices.iter().filter(|d| d.kind == kind).count() + 1;
        self.devices.push(Device {
            id: format!("{}{n}", kind.prefix()),
            kind,
            lease: None,
            bound_app: None,
        });
        self.devices.len() - 1
    }

    /// How many devices of `kind` the pool has (free or leased).
    pub fn count(&self, kind: Kind) -> usize {
        self.devices.iter().filter(|d| d.kind == kind).count()
    }

    /// Drop expired leases and free their devices.
    pub fn sweep(&mut self, now: Instant) {
        let expired: Vec<String> = self
            .leases
            .iter()
            .filter(|(_, l)| l.expires <= now)
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            self.drop_lease(&id);
        }
    }

    fn drop_lease(&mut self, lease_id: &str) {
        if let Some(l) = self.leases.remove(lease_id) {
            if let Some(d) = self.devices.iter_mut().find(|d| d.id == l.device_id) {
                d.lease = None;
                d.bound_app = None;
            }
        }
    }

    pub fn list(&mut self, now: Instant, kind: Option<Kind>, free_only: bool) -> Value {
        self.sweep(now);
        let items: Vec<Value> = self
            .devices
            .iter()
            .filter(|d| kind.is_none_or(|k| d.kind == k))
            .filter(|d| !free_only || d.lease.is_none())
            .map(|d| {
                let lease = d.lease.as_ref().and_then(|id| self.leases.get(id));
                json!({
                    "device_id": d.id,
                    "kind": d.kind.as_str(),
                    "source": "virtual",
                    "name": format!("virtual {}", d.kind.as_str()),
                    "holder": lease.map(|l| l.agent.clone()),
                    "bound_app": d.bound_app,
                    "expires_in": lease.map(|l| l.expires.saturating_duration_since(now).as_secs()),
                })
            })
            .collect();
        Value::Array(items)
    }

    /// Lease a device: by `device_id`, or any free one of `kind` (a new virtual one is created
    /// when all are taken).
    pub fn claim(&mut self, now: Instant, device_id: Option<&str>, kind: Option<Kind>, agent: &str) -> Result<Value> {
        self.sweep(now);
        let idx = match (device_id, kind) {
            (Some(id), _) => match self.devices.iter().position(|d| d.id == id) {
                Some(i) => {
                    if let Some(l) = self.devices[i].lease.as_ref().and_then(|l| self.leases.get(l)) {
                        bail!("device {id} is held by {:?}", l.agent);
                    }
                    i
                }
                None if id.starts_with("vmouse-") || id.starts_with("vkbd-") => {
                    bail!("no device {id}; claim by kind to create a new virtual device")
                }
                None => bail!(
                    "no device {id}: physical devices (Raw Input) are not implemented yet; \
                     use a virtual one (kind=mouse|keyboard)"
                ),
            },
            (None, Some(k)) => match self.devices.iter().position(|d| d.kind == k && d.lease.is_none()) {
                Some(i) => i,
                None => self.add_virtual(k),
            },
            (None, None) => bail!("give device_id or kind (mouse|keyboard)"),
        };
        let lease_id = format!("lease-{}", self.next_lease);
        self.next_lease += 1;
        let device_id = self.devices[idx].id.clone();
        self.devices[idx].lease = Some(lease_id.clone());
        self.devices[idx].bound_app = None;
        self.leases.insert(
            lease_id.clone(),
            Lease { device_id: device_id.clone(), agent: agent.to_string(), expires: now + LEASE_TTL },
        );
        Ok(json!({
            "device_id": device_id,
            "kind": self.devices[idx].kind.as_str(),
            "lease_id": lease_id,
            "expires_in": LEASE_TTL.as_secs(),
        }))
    }

    fn live_lease(&mut self, now: Instant, lease_id: &str) -> Result<()> {
        self.sweep(now);
        if !self.leases.contains_key(lease_id) {
            bail!("unknown or expired lease {lease_id}");
        }
        Ok(())
    }

    pub fn release(&mut self, now: Instant, lease_id: &str) -> Result<()> {
        self.live_lease(now, lease_id)?;
        self.drop_lease(lease_id);
        Ok(())
    }

    /// Renew a lease for another [`LEASE_TTL`].
    pub fn heartbeat(&mut self, now: Instant, lease_id: &str) -> Result<Value> {
        self.live_lease(now, lease_id)?;
        if let Some(l) = self.leases.get_mut(lease_id) {
            l.expires = now + LEASE_TTL;
        }
        Ok(json!({ "lease_id": lease_id, "expires_in": LEASE_TTL.as_secs() }))
    }

    /// Bind the leased device to `app_id` (the caller checks that the app exists). Renews the lease.
    pub fn bind(&mut self, now: Instant, lease_id: &str, app_id: &str) -> Result<Value> {
        self.live_lease(now, lease_id)?;
        let l = self.leases.get_mut(lease_id).expect("checked above");
        l.expires = now + LEASE_TTL;
        let device_id = l.device_id.clone();
        if let Some(d) = self.devices.iter_mut().find(|d| d.id == device_id) {
            d.bound_app = Some(app_id.to_string());
        }
        Ok(json!({ "device_id": device_id, "app_id": app_id }))
    }

    /// Forget every binding to `app_id` (on detach). Leases stay.
    pub fn unbind_app(&mut self, app_id: &str) {
        for d in &mut self.devices {
            if d.bound_app.as_deref() == Some(app_id) {
                d.bound_app = None;
            }
        }
    }

    /// Check an input call's optional `device_id`: it must exist and be bound to `app_id`.
    pub fn check_input_device(&mut self, now: Instant, app_id: &str, device_id: &str) -> Result<()> {
        self.sweep(now);
        match self.devices.iter().find(|d| d.id == device_id) {
            None => bail!("no device {device_id}"),
            Some(d) if d.bound_app.as_deref() != Some(app_id) => {
                bail!("device {device_id} is not bound to {app_id} (claim_device + bind_device first)")
            }
            Some(_) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &Value, k: &str) -> String {
        v[k].as_str().unwrap().to_string()
    }

    #[test]
    fn claim_by_kind_creates_on_demand() {
        let t0 = Instant::now();
        let mut p = DevicePool::new();
        let a = p.claim(t0, None, Some(Kind::Mouse), "a").unwrap();
        assert_eq!(s(&a, "device_id"), "vmouse-1");
        let b = p.claim(t0, None, Some(Kind::Mouse), "b").unwrap();
        assert_eq!(s(&b, "device_id"), "vmouse-2");
        assert!(p.claim(t0, Some("vmouse-1"), None, "c").is_err());
        assert_eq!(p.list(t0, Some(Kind::Mouse), true).as_array().unwrap().len(), 0);
        assert!(p.claim(t0, Some("hid-123"), None, "c").unwrap_err().to_string().contains("not implemented"));
    }

    #[test]
    fn lease_expires_without_heartbeat() {
        let t0 = Instant::now();
        let mut p = DevicePool::new();
        let lease = s(&p.claim(t0, None, Some(Kind::Keyboard), "bot").unwrap(), "lease_id");
        p.bind(t0, &lease, "app-1").unwrap();
        assert!(p.check_input_device(t0, "app-1", "vkbd-1").is_ok());

        let late = t0 + LEASE_TTL + Duration::from_secs(1);
        assert!(p.heartbeat(late, &lease).is_err());
        assert!(p.check_input_device(late, "app-1", "vkbd-1").is_err());
        let free = p.list(late, Some(Kind::Keyboard), true);
        assert_eq!(free[0]["device_id"], "vkbd-1");
        assert!(free[0]["holder"].is_null());
        // free again: the next claim gets the same device
        assert_eq!(s(&p.claim(late, None, Some(Kind::Keyboard), "x").unwrap(), "device_id"), "vkbd-1");
    }

    #[test]
    fn heartbeat_renews() {
        let t0 = Instant::now();
        let mut p = DevicePool::new();
        let lease = s(&p.claim(t0, Some("vmouse-1"), None, "bot").unwrap(), "lease_id");
        p.heartbeat(t0 + Duration::from_secs(20), &lease).unwrap();
        p.heartbeat(t0 + Duration::from_secs(40), &lease).unwrap();
        assert!(p.heartbeat(t0 + Duration::from_secs(71), &lease).is_err());
    }

    #[test]
    fn release_and_unbind() {
        let t0 = Instant::now();
        let mut p = DevicePool::new();
        let lease = s(&p.claim(t0, None, Some(Kind::Mouse), "bot").unwrap(), "lease_id");
        p.bind(t0, &lease, "app-7").unwrap();
        p.unbind_app("app-7");
        assert!(p.check_input_device(t0, "app-7", "vmouse-1").is_err());
        p.release(t0, &lease).unwrap();
        assert!(p.release(t0, &lease).is_err());
    }
}
