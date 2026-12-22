//! Match proof traffic only after reconciling pktmon's NIC inventory and ETL.
use crate::artifacts::{
    artifact_id, check_journaled_file, record_artifact, remove_journaled, remove_recorded,
};
use crate::host::{HOLE_TIMEOUT, Reader, WinHost, script, whole};
use crate::proof::Evidence;
use crate::types::{IfClass, Plan, Prefix, classify};
use cashpilot_securevm_core::Ctx;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead, BufReader, Read},
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    path::{Path, PathBuf},
};

#[derive(Clone, Default)]
struct Nic {
    kind: i32,
    name: String,
    driver: String,
    index: i32,
    ext: i32,
    twin_of: Option<i32>,
    secondary: bool,
}
fn int(v: &Value) -> i32 {
    v.as_i64()
        .and_then(|i| i.try_into().ok())
        .or_else(|| v.as_str()?.trim().parse().ok())
        .unwrap_or_default()
}
fn inventory(v: &Value, out: &mut BTreeMap<i32, Nic>) {
    if let Some(items) = v.as_array() {
        for item in items {
            inventory(item, out)
        }
    }
    let Some(obj) = v.as_object() else { return };
    let mut n = Nic::default();
    let (mut id, mut twin) = (0, 0);
    for (key, val) in obj {
        let text = val.as_str().unwrap_or_default();
        match key.to_ascii_lowercase().as_str() {
            "id" => id = int(val),
            "name" => n.name = text.into(),
            "drivername" => n.driver = text.into(),
            "secondaryid" => {
                n.secondary = true;
                twin = int(val)
            }
            "ifindex" => n.index = int(val),
            "type" | "componenttype" => {
                n.kind = match text
                    .to_ascii_lowercase()
                    .replace([' ', '-', '_'], "")
                    .as_str()
                {
                    "miniport" => 2,
                    "vmsvmnic" | "vmnic" => 5,
                    "vmsminiport" | "hostvnic" => 6,
                    "vmsextminiport" | "extensionminiport" => 7,
                    "vmsprotocolnic" => 8,
                    "netvscminiport" | "netvsc" => 9,
                    _ => int(val),
                }
            }
            "properties" => {
                for prop in val.as_array().into_iter().flatten() {
                    match prop["Name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_ascii_lowercase()
                        .as_str()
                    {
                        "ifindex" => n.index = int(&prop["Value"]),
                        "ext ifindex" => n.ext = int(&prop["Value"]),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if id > 0 && !n.name.is_empty() && matches!(n.kind, 2 | 5..=9) {
        if out
            .get(&id)
            .is_none_or(|old| old.twin_of.is_some() || (old.secondary && !n.secondary))
        {
            out.insert(id, n.clone());
        }
        if twin > 0 && twin != id {
            out.entry(twin).or_insert(Nic {
                kind: 2,
                twin_of: Some(id),
                ..n
            });
        }
    }
    for child in obj.values() {
        inventory(child, out)
    }
}

pub struct Capture {
    root: PathBuf,
    rel: String,
    etl: PathBuf,
    dir_id: String,
    id: String,
    stats: Value,
    nics: BTreeMap<i32, Nic>,
    classes: BTreeMap<i32, &'static str>,
    subnet: Prefix,
    gateway: IpAddr,
}
impl Capture {
    pub fn start(h: &WinHost, ctx: &Ctx, p: &Plan) -> Result<Self, String> {
        let v: Value = h.call(ctx, script!("buildPrelude", "PktmonList"), json!({}))?;
        let mut nics = BTreeMap::new();
        inventory(
            &serde_json::from_str(v["list"].as_str().ok_or("missing pktmon inventory")?)
                .map_err(|e| e.to_string())?,
            &mut nics,
        );
        if nics.is_empty() {
            return Err("no pktmon interfaces".into());
        }
        let host = h.read_host_net(ctx, &[])?;
        let mut classes = BTreeMap::new();
        for i in &host.interfaces {
            classes.insert(
                i.if_index,
                match classify(i, &p.switch_id) {
                    IfClass::Ours => "vnic",
                    IfClass::Physical => "physical",
                    IfClass::Tunnel => "tunnel",
                    _ => "",
                },
            );
        }
        let root = PathBuf::from(&h.dir);
        let rel = format!("proof/pktmon-{}-{}", p.owner, crate::build::random_hex(16)?);
        for name in ["proof", &rel] {
            let path = root.join(name);
            if name == "proof" && path.is_dir() {
                check_journaled_file(&root, &path)?;
            } else {
                std::fs::create_dir(&path).map_err(|e| e.to_string())?;
                record_artifact(&root, name).inspect_err(|_| {
                    // Without its record no later proof could use or delete it.
                    let _ = std::fs::remove_dir(&path);
                })?;
            }
        }
        // Use native separators in ETW and Join-Path comparisons.
        let etl = root
            .join(Path::new(&rel).components().collect::<PathBuf>())
            .join("capture.etl");
        let mut capture = Self {
            dir_id: artifact_id(&root.join(&rel))?,
            root,
            rel,
            etl,
            id: String::new(),
            stats: Value::Null,
            nics,
            classes,
            subnet: p.subnet,
            gateway: p.gateway,
        };
        // An interrupt waits for this script, so it never leaves a session behind.
        let started = whole(ctx).and_then(|ctx| {
            h.call::<Value>(
                &ctx,
                script!("buildPrelude", "nicPacketsPrelude", "PktmonStart"),
                json!({"etl":capture.etl}),
            )
        });
        let noted = artifact_id(&capture.etl).and_then(|id| {
            capture.id = id;
            record_artifact(&capture.root, &capture.trace())
        });
        match started {
            Ok(v) if v["ok"] == true && noted.is_ok() => {
                capture.stats = v["stats"].clone();
                Ok(capture)
            }
            started => {
                // The script can fail after pktmon started, and so can reading the
                // trace's file ID. Stop only that session, and ask twice.
                let halt = || capture.halt(h, &ctx.without_cancel().with_timeout(HOLE_TIMEOUT));
                let stopped = halt().or_else(|_| halt());
                // A trace without an ID is in no journal, so this leaves it alone.
                if stopped.is_ok() || capture.id.is_empty() {
                    capture.clean();
                }
                started?;
                noted?;
                Err("pktmon start not confirmed".into())
            }
        }
    }
    fn trace(&self) -> String {
        format!("{}/capture.etl", self.rel)
    }
    fn export_name(&self, id: i32) -> String {
        format!("{}/c{id}.pcapng", self.rel)
    }
    /// Stops this proof's own session and takes over the finalized trace.
    /// The script checks the running session's path, and its file ID when that is
    /// known, and fails unless pktmon stopped it. pktmon then leaves the trace at the same path
    /// under a new file ID, so only a successful stop makes that ID ours.
    fn halt(&self, h: &WinHost, ctx: &Ctx) -> Result<Value, String> {
        let meta = h.call(
            ctx,
            script!(
                "buildPrelude",
                "diskIdentityPrelude",
                "nicPacketsPrelude",
                "PktmonStop"
            ),
            json!({"etl":self.etl,"etlId":self.id}),
        )?;
        if let Err(e) = self.adopt() {
            self.clean();
            return Err(e);
        }
        Ok(meta)
    }
    fn adopt(&self) -> Result<(), String> {
        let dir = self.root.join(&self.rel);
        check_journaled_file(&self.root, &dir)?;
        if artifact_id(&dir)? != self.dir_id {
            return Err("capture folder changed".into());
        }
        if !std::fs::symlink_metadata(&self.etl).is_ok_and(|m| m.is_file()) {
            return Err("pktmon left no finished trace".into());
        }
        let id = artifact_id(&self.etl)?;
        record_artifact(&self.root, &self.trace()).inspect_err(|_| {
            // Without its record nobody could tell later whose trace this is.
            let _ = remove_recorded(&self.root, &self.trace(), &[id]);
        })
    }
    /// Deletes what the journal records for this capture, and nothing else.
    fn clean(&self) {
        for id in self.nics.keys() {
            let _ = remove_journaled(&self.root, &self.export_name(*id));
        }
        let _ = remove_journaled(&self.root, &self.trace());
        let _ = remove_journaled(&self.root, &self.rel);
    }
    pub fn stop(
        &self,
        h: &WinHost,
        ctx: &Ctx,
        filters: &[(IpAddr, u16)],
        dns_name: &str,
        e: &mut Evidence,
    ) -> Result<(), String> {
        // While the session may still run, its trace stays.
        let meta = self.halt(h, ctx)?;
        let result = self.export(h, ctx, &meta, filters, dns_name, e);
        self.clean();
        result
    }
    fn export(
        &self,
        h: &WinHost,
        ctx: &Ctx,
        meta: &Value,
        filters: &[(IpAddr, u16)],
        dns_name: &str,
        e: &mut Evidence,
    ) -> Result<(), String> {
        if let Some(e) = meta["problem"].as_str().filter(|e| !e.is_empty()) {
            return Err(e.into());
        }
        if meta["filtered"] != false {
            return Err("pktmon filters active or unread".into());
        }
        let mut seen = BTreeSet::new();
        for comp in meta["components"]
            .as_array()
            .ok_or("missing trace components")?
        {
            let kind = int(&comp["type"]);
            if !matches!(kind, 2 | 5..=9) {
                continue;
            }
            let id = int(&comp["id"]);
            let n = self.nics.get(&id).ok_or("unexpected trace NIC")?;
            if n.kind != kind
                || n.index != int(&comp["ifIndex"])
                || !n
                    .driver
                    .eq_ignore_ascii_case(comp["driver"].as_str().unwrap_or_default())
            {
                return Err("trace NIC changed".into());
            }
            seen.insert(id);
        }
        if self
            .nics
            .iter()
            .any(|(id, n)| n.twin_of.is_none() && !seen.contains(id))
        {
            return Err("trace NIC missing".into());
        }
        let dir = self.etl.parent().ok_or("missing trace directory")?;
        let exports: Vec<_> = self.nics.keys().map(|id| self.export_name(*id)).collect();
        let exists = |rel: &String| std::fs::symlink_metadata(self.root.join(rel)).is_ok();
        if exports.iter().any(exists) {
            return Err("an export already exists".into());
        }
        check_journaled_file(&self.root, &self.etl)?;
        let exported_files = h.call::<Value>(
            ctx,
            script!("buildPrelude", "PktmonExport"),
            json!({
                "etl": self.etl,
                "dir": dir,
                "components": self.nics.keys().collect::<Vec<_>>()
            }),
        );
        // Record them even when the export failed part way, so they are deleted.
        for rel in exports.iter().filter(|rel| exists(rel)) {
            record_artifact(&self.root, rel)?;
        }
        let v = exported_files?;
        let mut exported = BTreeSet::new();
        let mut saw = BTreeSet::new();
        let ext = self
            .nics
            .values()
            .find(|n| n.ext > 0 && self.classes.get(&n.index) == Some(&"vnic"))
            .map(|n| n.ext);
        for f in v["files"].as_array().ok_or("missing exports")? {
            let id = int(&f["id"]);
            let n = self.nics.get(&id).ok_or("unexpected export")?;
            let path = dir.join(format!("c{id}.pcapng"));
            if f["path"] != json!(path) || !exported.insert(id) {
                return Err("unexpected export path".into());
            }
            check_journaled_file(&self.root, &path)?;
            let class = if ext.is_some_and(|i| n.index == i || (n.index <= 0 && n.ext == i)) {
                "switch"
            } else {
                self.classes.get(&n.index).copied().unwrap_or("")
            };
            let result = scan(&path, |src, dst, proto, port, payload| {
                if !filters.iter().any(|&(ip, p)| {
                    ip == dst
                        && (p == 0 || (p == port && proto == if p == 53 { "UDP" } else { "TCP" }))
                }) {
                    return;
                }
                // A probe's TCP port is random, so the target and the port name it. Port 53
                // is shared with this PC's own queries, and behind the NAT they have the same
                // source. There the name in the query tells.
                let from_guest = self.subnet.contains(src) && src != self.gateway;
                if (proto, port) == ("UDP", 53) && !from_guest && !may_ask_for(payload, dns_name) {
                    return;
                }
                match class {
                    "switch" => {}
                    "vnic" => e.delivered = true,
                    _ => {
                        let left = e.left.get_or_insert_default();
                        if left.len() < 128 {
                            left.push(json!({
                                "component": n.name,
                                "class": class,
                                "src": src,
                                "dst": dst,
                                "proto": proto,
                                "port": port,
                                "dropped": false
                            }))
                        }
                    }
                }
            });
            remove_journaled(&self.root, &self.export_name(id))?;
            if result? {
                saw.insert(n.twin_of.unwrap_or(id));
            }
        }
        let physical_seen = saw
            .iter()
            .any(|id| self.classes.get(&self.nics[id].index) == Some(&"physical"));
        for (id, n) in &self.nics {
            if n.twin_of.is_some() {
                continue;
            }
            if !exported.contains(id) {
                return Err("missing NIC export".into());
            }
            let class = self.classes.get(&n.index).copied().unwrap_or("");
            if saw.contains(id) || !matches!(class, "physical" | "vnic") {
                continue;
            }
            let key = n.index.to_string();
            match (self.stats[&key].as_u64(), meta["stats"][&key].as_u64()) {
                (Some(a), Some(b)) if a == b => {}
                (Some(_), Some(_)) => return Err("capture missed active NIC".into()),
                _ if class == "physical" && physical_seen => {}
                _ => return Err("capture lacks packet evidence".into()),
            }
        }
        Ok(())
    }
}

/// Whether the DNS query `q` asks for `name`, or is cut off before it says so. A
/// query that shows another name is somebody else's.
fn may_ask_for(q: &[u8], name: &str) -> bool {
    let mut want = Vec::new();
    for label in name.split('.') {
        want.push(label.len() as u8);
        want.extend(label.bytes());
    }
    want.push(0);
    let question = q.get(12..).unwrap_or_default();
    question
        .iter()
        .zip(&want)
        .all(|(a, b)| a.eq_ignore_ascii_case(b))
}

// Scan bounded blocks, including section-specific byte order and link tables.
fn scan(
    path: &Path,
    mut keep: impl FnMut(IpAddr, IpAddr, &str, u16, &[u8]),
) -> Result<bool, String> {
    #[cfg(windows)]
    let f = crate::artifacts::win::open(path, windows_sys::Win32::Foundation::GENERIC_READ)
        .and_then(|f| {
            crate::artifacts::win::trusted(&f, false)?;
            Ok(f)
        });
    #[cfg(not(windows))]
    let f = std::fs::File::open(path);
    let mut input = BufReader::new(f.map_err(|e| e.to_string())?);
    let mut links = Vec::new();
    let mut saw = false;
    let mut little = true;
    for count in 0..1 << 26 {
        if input.fill_buf().map_err(|e| e.to_string())?.is_empty() {
            return if links.is_empty() {
                Err("missing capture interface".into())
            } else {
                Ok(saw)
            };
        }
        let mut hdr = [0u8; 12];
        input.read_exact(&mut hdr).map_err(|e| e.to_string())?;
        let section = hdr[..4] == [10, 13, 13, 10];
        if section {
            little = match hdr[8..12] {
                [77, 60, 43, 26] => true,
                [26, 43, 60, 77] => false,
                _ => return Err("invalid byte order".into()),
            };
            links.clear();
        } else if count == 0 {
            return Err("missing section".into());
        }
        let u32_at = |b: &[u8]| {
            let a = b[..4].try_into().unwrap();
            (if little {
                u32::from_le_bytes(a)
            } else {
                u32::from_be_bytes(a)
            }) as usize
        };
        let len = u32_at(&hdr[4..]);
        if !(12..=1 << 20).contains(&len) || len % 4 != 0 || (section && len < 28) {
            return Err("invalid capture length".into());
        }
        let mut block = vec![0; len - 8];
        block[..4].copy_from_slice(&hdr[8..]);
        input
            .read_exact(&mut block[4..])
            .map_err(|e| e.to_string())?;
        if u32_at(&block[len - 12..]) != len {
            return Err("truncated capture".into());
        }
        let b = &block[..len - 12];
        let (link, data) = match u32_at(&hdr) {
            1 if b.len() >= 8 => {
                let tag = [b[0], b[1]];
                let link = if little {
                    u16::from_le_bytes(tag)
                } else {
                    u16::from_be_bytes(tag)
                };
                if !matches!(link, 1 | 101) || b[2..4] != [0, 0] {
                    return Err("unsupported capture interface".into());
                }
                links.push(link);
                continue;
            }
            6 if b.len() >= 20 => (
                *links.get(u32_at(b)).ok_or("unknown interface")?,
                b[20..].get(..u32_at(&b[12..])).ok_or("truncated packet")?,
            ),
            3 if b.len() >= 4 => (
                *links.first().ok_or("unknown interface")?,
                &b[4..4 + u32_at(b).min(b.len() - 4)],
            ),
            1 | 3 | 6 => return Err("broken capture block".into()),
            _ => continue,
        };
        saw |= !data.is_empty();
        if let Some((src, dst, proto, port, payload)) = frame(link, data) {
            keep(src, dst, proto, port, payload)
        }
    }
    Err("capture block limit".into())
}
/// Source, destination, protocol, port, and for UDP what the packet carries.
type Packet<'a> = (IpAddr, IpAddr, &'static str, u16, &'a [u8]);
fn frame(link: u16, mut b: &[u8]) -> Option<Packet<'_>> {
    if link == 1 {
        b = b.get(12..)?;
        while matches!(b.get(..2)?, [0x81, 0] | [0x88, 0xa8]) {
            b = b.get(4..)?;
        }
        if !matches!(b.get(..2)?, [8, 0] | [0x86, 0xdd]) {
            return None;
        }
        b = &b[2..];
    }
    let (src, dst, proto, offset) = match b.first()? >> 4 {
        4 if b.len() >= 20 && b[0] & 15 >= 5 => {
            let addr = |i| IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(&b[i..i + 4]).unwrap()));
            (addr(12), addr(16), b[9], usize::from(b[0] & 15) * 4)
        }
        6 if b.len() >= 40 => {
            let addr = |i| IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(&b[i..i + 16]).unwrap()));
            (addr(8), addr(24), b[6], 40)
        }
        _ => return None,
    };
    let proto = match proto {
        6 => "TCP",
        17 => "UDP",
        _ => "",
    };
    let port = b
        .get(offset + 2..offset + 4)
        .map(|s| u16::from_be_bytes([s[0], s[1]]))
        .unwrap_or_default();
    let payload = b.get(offset + 8..).filter(|_| proto == "UDP");
    Some((src, dst, proto, port, payload.unwrap_or_default()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_query_that_shows_another_name_is_somebody_elses() {
        let query = |name: &str| {
            let mut q = vec![0; 12];
            for label in name.split('.') {
                q.push(label.len() as u8);
                q.extend(label.bytes());
            }
            q.extend([0, 0, 1, 0, 1]);
            q
        };
        let name = "cpd-0123456789abcdef.example.com";
        let ours = query(name);
        // Cut anywhere, it can still be ours.
        for len in 0..=ours.len() {
            assert!(may_ask_for(&ours[..len], name), "{len}");
        }
        assert!(may_ask_for(&query(&name.to_uppercase()), name));
        let long = [&*"a".repeat(60), "tailscale.com"].join(".");
        for other in [
            "example.com",
            "login.tailscale.com",
            "cpd-0123456789abcdee.example.com",
            "cpd-0123456789abcdef.example.com.lan",
            &long,
        ] {
            assert!(!may_ask_for(&query(other), name), "{other}");
        }
        assert!(!may_ask_for(&query(&long)[..30], name));
    }
    #[test]
    fn b1_capture_reads_raw_dns_and_rejects_truncated_blocks() {
        let dir = crate::artifacts::test_dir();
        let file = tempfile::NamedTempFile::new_in(&dir).unwrap();
        let mut bytes = Vec::new();
        for word in [
            0x0a0d0d0au32,
            28,
            0x1a2b3c4d,
            1,
            u32::MAX,
            u32::MAX,
            28,
            1,
            20,
            101,
            65535,
            20,
            6,
            60,
            0,
            0,
            0,
            28,
            28,
        ] {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        bytes.extend_from_slice(&[
            0x45, 0, 0, 28, 0, 0, 0, 0, 64, 17, 0, 0, 10, 0, 0, 2, 192, 0, 2, 1, 4, 0, 0, 53, 0, 8,
            0, 0,
        ]);
        bytes.extend_from_slice(&60u32.to_le_bytes());
        std::fs::write(file.path(), &bytes).unwrap();
        let mut observed = vec![];
        assert!(
            scan(file.path(), |_, dst, proto, port, _| observed.push((
                dst.to_string(),
                proto.to_owned(),
                port
            )))
            .unwrap()
        );
        assert_eq!(observed, [("192.0.2.1".into(), "UDP".into(), 53)]);
        bytes.pop();
        std::fs::write(file.path(), bytes).unwrap();
        assert!(scan(file.path(), |_, _, _, _, _| {}).is_err());
    }
}
