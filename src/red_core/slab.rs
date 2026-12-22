use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::hash::{crc32_ieee, SlotId, SlotKey};

const FILE_MAGIC: &[u8; 8] = b"REDDUST1";
const FILE_VERSION: u32 = 1;
const FILE_HEADER_LEN: usize = 16;

const REC_MAGIC: &[u8; 4] = b"RSLT";
const REC_HEADER_LEN: usize = 36;
const OP_PUT: u8 = 1;
const OP_INVALIDATE: u8 = 2;
const OP_MANIFEST: u8 = 3;
const COMMITTED_OFFSET_IN_REC: u64 = 6;
const MANIFEST_MAGIC: &[u8; 4] = b"RMNF";
const MANIFEST_VERSION: u32 = 3;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CoatQuality {
    Dry = 0,
    Primer = 1,
    Polished = 2,
    Sealed = 3,
}

impl CoatQuality {
    fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Dry),
            1 => Some(Self::Primer),
            2 => Some(Self::Polished),
            3 => Some(Self::Sealed),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlabRecord {
    pub slot_id: SlotId,
    pub key: SlotKey,
    pub quality: CoatQuality,
    pub deps: Vec<SlotId>,
    pub code: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestFileEntry {
    pub path: String,
    pub mtime_ns: u64,
    pub size: u64,
    pub content_hash: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestDispatchEntry {
    pub class_name: String,
    pub method_name: String,
    pub slot: SlotId,
    pub num_params: u16,
    pub has_rest: bool,
    pub kw_params: Vec<String>,
    pub has_kw_rest: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestSlotDebugEntry {
    pub slot: SlotId,
    pub file: String,
    pub name: String,
    pub def_line: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SlabManifest {
    pub files: Vec<ManifestFileEntry>,
    pub symbols: Vec<String>,
    pub shapes: Vec<Vec<u32>>,
    pub class_ancestors: Vec<(String, Vec<String>)>,
    pub class_fields: BTreeMap<String, Vec<String>>,
    pub slot_map: BTreeMap<String, SlotId>,
    pub next_slot_id: SlotId,
    pub entry_slot: SlotId,
    pub slot_names: Vec<String>,
    pub dispatch_entries: Vec<ManifestDispatchEntry>,
    pub slot_debug_entries: Vec<ManifestSlotDebugEntry>,
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    out.extend_from_slice(&(b.len() as u32).to_le_bytes());
    out.extend_from_slice(b);
}

fn read_u32(buf: &[u8], pos: &mut usize) -> Option<u32> {
    let end = pos.checked_add(4)?;
    let v = u32::from_le_bytes(buf.get(*pos..end)?.try_into().ok()?);
    *pos = end;
    Some(v)
}

fn read_u64(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let end = pos.checked_add(8)?;
    let v = u64::from_le_bytes(buf.get(*pos..end)?.try_into().ok()?);
    *pos = end;
    Some(v)
}

fn read_str(buf: &[u8], pos: &mut usize) -> Option<String> {
    let len = read_u32(buf, pos)? as usize;
    let end = pos.checked_add(len)?;
    let s = std::str::from_utf8(buf.get(*pos..end)?).ok()?.to_string();
    *pos = end;
    Some(s)
}

impl SlabManifest {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(MANIFEST_MAGIC);
        out.extend_from_slice(&MANIFEST_VERSION.to_le_bytes());

        out.extend_from_slice(&(self.files.len() as u32).to_le_bytes());
        for f in &self.files {
            push_str(&mut out, &f.path);
            out.extend_from_slice(&f.mtime_ns.to_le_bytes());
            out.extend_from_slice(&f.size.to_le_bytes());
            out.extend_from_slice(&f.content_hash.to_le_bytes());
        }

        out.extend_from_slice(&(self.symbols.len() as u32).to_le_bytes());
        for sym in &self.symbols {
            push_str(&mut out, sym);
        }

        out.extend_from_slice(&(self.shapes.len() as u32).to_le_bytes());
        for fields in &self.shapes {
            out.extend_from_slice(&(fields.len() as u32).to_le_bytes());
            for &sym_id in fields {
                out.extend_from_slice(&sym_id.to_le_bytes());
            }
        }

        out.extend_from_slice(&(self.class_ancestors.len() as u32).to_le_bytes());
        for (cls, ancs) in &self.class_ancestors {
            push_str(&mut out, cls);
            out.extend_from_slice(&(ancs.len() as u32).to_le_bytes());
            for anc in ancs {
                push_str(&mut out, anc);
            }
        }

        out.extend_from_slice(&(self.class_fields.len() as u32).to_le_bytes());
        for (cls, fields) in &self.class_fields {
            push_str(&mut out, cls);
            out.extend_from_slice(&(fields.len() as u32).to_le_bytes());
            for f in fields {
                push_str(&mut out, f);
            }
        }

        out.extend_from_slice(&(self.slot_map.len() as u32).to_le_bytes());
        for (name, &sid) in &self.slot_map {
            push_str(&mut out, name);
            out.extend_from_slice(&sid.to_le_bytes());
        }

        out.extend_from_slice(&self.next_slot_id.to_le_bytes());
        out.extend_from_slice(&self.entry_slot.to_le_bytes());

        out.extend_from_slice(&(self.slot_names.len() as u32).to_le_bytes());
        for name in &self.slot_names {
            push_str(&mut out, name);
        }

        out.extend_from_slice(&(self.dispatch_entries.len() as u32).to_le_bytes());
        for d in &self.dispatch_entries {
            push_str(&mut out, &d.class_name);
            push_str(&mut out, &d.method_name);
            out.extend_from_slice(&d.slot.to_le_bytes());
            out.extend_from_slice(&d.num_params.to_le_bytes());
            out.push(u8::from(d.has_rest));
            out.extend_from_slice(&(d.kw_params.len() as u32).to_le_bytes());
            for kp in &d.kw_params {
                push_str(&mut out, kp);
            }
            out.push(u8::from(d.has_kw_rest));
        }

        out.extend_from_slice(&(self.slot_debug_entries.len() as u32).to_le_bytes());
        for sd in &self.slot_debug_entries {
            out.extend_from_slice(&sd.slot.to_le_bytes());
            push_str(&mut out, &sd.file);
            push_str(&mut out, &sd.name);
            out.extend_from_slice(&sd.def_line.to_le_bytes());
        }

        out
    }

    pub fn decode(buf: &[u8]) -> Option<Self> {
        if buf.len() < 8 || &buf[0..4] != MANIFEST_MAGIC {
            return None;
        }
        let mut pos = 4;
        if read_u32(buf, &mut pos)? != MANIFEST_VERSION {
            return None;
        }

        let file_count = read_u32(buf, &mut pos)? as usize;
        let mut files = Vec::with_capacity(file_count);
        for _ in 0..file_count {
            files.push(ManifestFileEntry {
                path: read_str(buf, &mut pos)?,
                mtime_ns: read_u64(buf, &mut pos)?,
                size: read_u64(buf, &mut pos)?,
                content_hash: read_u64(buf, &mut pos)?,
            });
        }

        let sym_count = read_u32(buf, &mut pos)? as usize;
        let mut symbols = Vec::with_capacity(sym_count);
        for _ in 0..sym_count {
            symbols.push(read_str(buf, &mut pos)?);
        }

        let shape_count = read_u32(buf, &mut pos)? as usize;
        let mut shapes = Vec::with_capacity(shape_count);
        for _ in 0..shape_count {
            let fcount = read_u32(buf, &mut pos)? as usize;
            let mut fields = Vec::with_capacity(fcount);
            for _ in 0..fcount {
                fields.push(read_u32(buf, &mut pos)?);
            }
            shapes.push(fields);
        }

        let anc_count = read_u32(buf, &mut pos)? as usize;
        let mut class_ancestors = Vec::with_capacity(anc_count);
        for _ in 0..anc_count {
            let cls = read_str(buf, &mut pos)?;
            let acount = read_u32(buf, &mut pos)? as usize;
            let mut ancs = Vec::with_capacity(acount);
            for _ in 0..acount {
                ancs.push(read_str(buf, &mut pos)?);
            }
            class_ancestors.push((cls, ancs));
        }

        let cf_count = read_u32(buf, &mut pos)? as usize;
        let mut class_fields = BTreeMap::new();
        for _ in 0..cf_count {
            let cls = read_str(buf, &mut pos)?;
            let fcount = read_u32(buf, &mut pos)? as usize;
            let mut fields = Vec::with_capacity(fcount);
            for _ in 0..fcount {
                fields.push(read_str(buf, &mut pos)?);
            }
            class_fields.insert(cls, fields);
        }

        let map_count = read_u32(buf, &mut pos)? as usize;
        let mut slot_map = BTreeMap::new();
        for _ in 0..map_count {
            let name = read_str(buf, &mut pos)?;
            let sid = read_u32(buf, &mut pos)?;
            slot_map.insert(name, sid);
        }

        let next_slot_id = read_u32(buf, &mut pos)?;
        let entry_slot = read_u32(buf, &mut pos)?;

        let sname_count = read_u32(buf, &mut pos)? as usize;
        let mut slot_names = Vec::with_capacity(sname_count);
        for _ in 0..sname_count {
            slot_names.push(read_str(buf, &mut pos)?);
        }

        let disp_count = read_u32(buf, &mut pos)? as usize;
        let mut dispatch_entries = Vec::with_capacity(disp_count);
        for _ in 0..disp_count {
            let class_name = read_str(buf, &mut pos)?;
            let method_name = read_str(buf, &mut pos)?;
            let slot = read_u32(buf, &mut pos)?;
            let end_np = pos.checked_add(2)?;
            let num_params = u16::from_le_bytes(buf.get(pos..end_np)?.try_into().ok()?);
            pos = end_np;
            let has_rest = *buf.get(pos)? != 0;
            pos += 1;
            let kw_count = read_u32(buf, &mut pos)? as usize;
            let mut kw_params = Vec::with_capacity(kw_count);
            for _ in 0..kw_count {
                kw_params.push(read_str(buf, &mut pos)?);
            }
            let has_kw_rest = *buf.get(pos)? != 0;
            pos += 1;
            dispatch_entries.push(ManifestDispatchEntry {
                class_name,
                method_name,
                slot,
                num_params,
                has_rest,
                kw_params,
                has_kw_rest,
            });
        }

        let dbg_count = read_u32(buf, &mut pos)? as usize;
        let mut slot_debug_entries = Vec::with_capacity(dbg_count);
        for _ in 0..dbg_count {
            let slot = read_u32(buf, &mut pos)?;
            let file = read_str(buf, &mut pos)?;
            let name = read_str(buf, &mut pos)?;
            let def_line = read_u32(buf, &mut pos)?;
            slot_debug_entries.push(ManifestSlotDebugEntry {
                slot,
                file,
                name,
                def_line,
            });
        }

        if pos != buf.len() {
            return None;
        }

        Some(Self {
            files,
            symbols,
            shapes,
            class_ancestors,
            class_fields,
            slot_map,
            next_slot_id,
            entry_slot,
            slot_names,
            dispatch_entries,
            slot_debug_entries,
        })
    }
}

/// Append-only, crash-safe binary machine-code store (`REDDUST1` / `red.dust`).
pub struct RawSlabFile {
    path: PathBuf,
    file: File,
    valid_len: u64,
    committed_records: usize,
    records: BTreeMap<SlotId, SlabRecord>,
    manifest: Option<SlabManifest>,
}

fn encode_record(
    op: u8,
    slot_id: SlotId,
    key: SlotKey,
    quality: CoatQuality,
    deps: &[SlotId],
    code: &[u8],
) -> Vec<u8> {
    let total = REC_HEADER_LEN + deps.len() * 4 + code.len() + 4;
    let mut rec = Vec::with_capacity(total);
    rec.extend_from_slice(REC_MAGIC);
    rec.push(op);
    rec.push(quality as u8);
    rec.push(1); // Compute CRC over committed = 1 state
    rec.push(0);
    rec.extend_from_slice(&slot_id.to_le_bytes());
    rec.extend_from_slice(&key.lo.to_le_bytes());
    rec.extend_from_slice(&key.hi.to_le_bytes());
    rec.extend_from_slice(&(deps.len() as u32).to_le_bytes());
    rec.extend_from_slice(&(code.len() as u32).to_le_bytes());
    for &dep in deps {
        rec.extend_from_slice(&dep.to_le_bytes());
    }
    rec.extend_from_slice(code);
    let crc = crc32_ieee(&rec);
    rec.extend_from_slice(&crc.to_le_bytes());
    rec
}

impl RawSlabFile {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path_buf = path.as_ref().to_path_buf();
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path_buf)?;

        let file_size = file.metadata()?.len();
        if file_size == 0 {
            let mut hdr = [0u8; FILE_HEADER_LEN];
            hdr[0..8].copy_from_slice(FILE_MAGIC);
            hdr[8..12].copy_from_slice(&FILE_VERSION.to_le_bytes());
            file.write_all(&hdr)?;
            file.sync_data()?;
            return Ok(Self {
                path: path_buf,
                file,
                valid_len: FILE_HEADER_LEN as u64,
                committed_records: 0,
                records: BTreeMap::new(),
                manifest: None,
            });
        }

        let mut buf = Vec::with_capacity(file_size as usize);
        file.seek(SeekFrom::Start(0))?;
        file.read_to_end(&mut buf)?;

        if buf.len() < FILE_HEADER_LEN || &buf[0..8] != FILE_MAGIC {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                "invalid red.dust file magic",
            ));
        }
        let version = u32::from_le_bytes(buf[8..12].try_into().unwrap());
        if version != FILE_VERSION {
            return Err(io::Error::new(
                ErrorKind::InvalidData,
                format!("unsupported red.dust version {version}"),
            ));
        }

        let mut pos = FILE_HEADER_LEN;
        let mut committed_records = 0usize;
        let mut records = BTreeMap::new();
        let mut manifest = None;

        while pos + REC_HEADER_LEN + 4 <= buf.len() {
            if &buf[pos..pos + 4] != REC_MAGIC {
                break;
            }
            let op = buf[pos + 4];
            let Some(quality) = CoatQuality::from_u8(buf[pos + 5]) else {
                break;
            };
            let committed = buf[pos + 6];
            if committed != 1 {
                break;
            }

            let slot_id = u32::from_le_bytes(buf[pos + 8..pos + 12].try_into().unwrap());
            let key_lo = u64::from_le_bytes(buf[pos + 12..pos + 20].try_into().unwrap());
            let key_hi = u64::from_le_bytes(buf[pos + 20..pos + 28].try_into().unwrap());
            let dep_count =
                u32::from_le_bytes(buf[pos + 28..pos + 32].try_into().unwrap()) as usize;
            let code_len = u32::from_le_bytes(buf[pos + 32..pos + 36].try_into().unwrap()) as usize;

            let Some(deps_bytes) = dep_count.checked_mul(4) else {
                break;
            };
            let Some(payload_end) = pos
                .checked_add(REC_HEADER_LEN)
                .and_then(|v| v.checked_add(deps_bytes))
                .and_then(|v| v.checked_add(code_len))
            else {
                break;
            };
            let Some(rec_end) = payload_end.checked_add(4) else {
                break;
            };
            if rec_end > buf.len() {
                break;
            }

            let expected_crc = u32::from_le_bytes(buf[payload_end..rec_end].try_into().unwrap());
            if crc32_ieee(&buf[pos..payload_end]) != expected_crc {
                break;
            }

            match op {
                OP_PUT => {
                    committed_records += 1;
                    let mut deps = Vec::with_capacity(dep_count);
                    let deps_start = pos + REC_HEADER_LEN;
                    for i in 0..dep_count {
                        let off = deps_start + i * 4;
                        deps.push(u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()));
                    }
                    let code_start = deps_start + deps_bytes;
                    let code = buf[code_start..payload_end].to_vec();
                    records.insert(
                        slot_id,
                        SlabRecord {
                            slot_id,
                            key: SlotKey {
                                lo: key_lo,
                                hi: key_hi,
                            },
                            quality,
                            deps,
                            code,
                        },
                    );
                }
                OP_INVALIDATE => {
                    committed_records += 1;
                    records.remove(&slot_id);
                }
                OP_MANIFEST => {
                    let code_start = pos + REC_HEADER_LEN + deps_bytes;
                    let Some(decoded) = SlabManifest::decode(&buf[code_start..payload_end]) else {
                        break;
                    };
                    committed_records += 1;
                    manifest = Some(decoded);
                }
                _ => break,
            }

            pos = rec_end;
        }

        let valid_len = pos as u64;
        if valid_len < buf.len() as u64 {
            file.set_len(valid_len)?;
            file.sync_data()?;
        }

        Ok(Self {
            path: path_buf,
            file,
            valid_len,
            committed_records,
            records,
            manifest,
        })
    }

    fn append_raw(
        &mut self,
        op: u8,
        slot_id: SlotId,
        key: SlotKey,
        quality: CoatQuality,
        deps: &[SlotId],
        code: &[u8],
    ) -> io::Result<()> {
        let mut rec = encode_record(op, slot_id, key, quality, deps, code);

        // Two-phase commit: write record with committed=0, flush, flip committed=1, flush.
        rec[COMMITTED_OFFSET_IN_REC as usize] = 0;
        let rec_start = self.valid_len;
        self.file.seek(SeekFrom::Start(rec_start))?;
        self.file.write_all(&rec)?;
        self.file.sync_data()?;

        self.file
            .seek(SeekFrom::Start(rec_start + COMMITTED_OFFSET_IN_REC))?;
        self.file.write_all(&[1u8])?;
        self.file.sync_data()?;

        self.valid_len = rec_start + rec.len() as u64;
        self.committed_records += 1;
        Ok(())
    }

    pub fn append_put(&mut self, rec: &SlabRecord) -> io::Result<u64> {
        self.append_raw(
            OP_PUT,
            rec.slot_id,
            rec.key,
            rec.quality,
            &rec.deps,
            &rec.code,
        )?;
        self.records.insert(rec.slot_id, rec.clone());
        Ok(self.valid_len)
    }

    pub fn append_invalidate(&mut self, slot_id: SlotId) -> io::Result<()> {
        self.append_raw(
            OP_INVALIDATE,
            slot_id,
            SlotKey { lo: 0, hi: 0 },
            CoatQuality::Dry,
            &[],
            &[],
        )?;
        self.records.remove(&slot_id);
        Ok(())
    }

    pub fn append_manifest(&mut self, manifest: &SlabManifest) -> io::Result<()> {
        let encoded = manifest.encode();
        self.append_raw(
            OP_MANIFEST,
            0,
            SlotKey { lo: 0, hi: 0 },
            CoatQuality::Dry,
            &[],
            &encoded,
        )?;
        self.manifest = Some(manifest.clone());
        Ok(())
    }

    pub fn manifest(&self) -> Option<&SlabManifest> {
        self.manifest.as_ref()
    }

    pub fn active_records(&self) -> &BTreeMap<SlotId, SlabRecord> {
        &self.records
    }

    pub fn file_len(&self) -> io::Result<u64> {
        Ok(self.file.metadata()?.len())
    }

    pub fn live_record_count(&self) -> usize {
        self.records
            .values()
            .filter(|r| r.quality != CoatQuality::Dry && !r.code.is_empty())
            .count()
    }

    pub fn dead_records(&self) -> usize {
        let live_manifest = usize::from(self.manifest.is_some());
        self.committed_records
            .saturating_sub(self.live_record_count() + live_manifest)
    }

    pub fn compact(&mut self) -> io::Result<u64> {
        let mut tmp_os = self.path.as_os_str().to_os_string();
        tmp_os.push(".compact.tmp");
        let tmp_path = PathBuf::from(tmp_os);
        {
            let mut tmp = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&tmp_path)?;

            let mut hdr = [0u8; FILE_HEADER_LEN];
            hdr[0..8].copy_from_slice(FILE_MAGIC);
            hdr[8..12].copy_from_slice(&FILE_VERSION.to_le_bytes());
            tmp.write_all(&hdr)?;

            for (&slot_id, rec) in &self.records {
                if rec.quality == CoatQuality::Dry || rec.code.is_empty() {
                    continue;
                }
                let encoded =
                    encode_record(OP_PUT, slot_id, rec.key, rec.quality, &rec.deps, &rec.code);
                tmp.write_all(&encoded)?;
            }
            if let Some(m) = &self.manifest {
                let m_bytes = m.encode();
                let encoded = encode_record(
                    OP_MANIFEST,
                    0,
                    SlotKey { lo: 0, hi: 0 },
                    CoatQuality::Dry,
                    &[],
                    &m_bytes,
                );
                tmp.write_all(&encoded)?;
            }
            tmp.sync_all()?;
        }

        fs::rename(&tmp_path, &self.path)?;
        let file = OpenOptions::new().read(true).write(true).open(&self.path)?;
        let new_len = file.metadata()?.len();
        self.file = file;
        self.valid_len = new_len;
        self.committed_records = self.live_record_count() + usize::from(self.manifest.is_some());
        Ok(new_len)
    }
}
