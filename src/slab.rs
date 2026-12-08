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
const COMMITTED_OFFSET_IN_REC: u64 = 6;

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

/// Append-only, crash-safe binary machine-code store (`REDDUST1` / `red.dust`).
pub struct RawSlabFile {
    path: PathBuf,
    file: File,
    valid_len: u64,
    committed_records: usize,
    records: BTreeMap<SlotId, SlabRecord>,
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
        self.committed_records
            .saturating_sub(self.live_record_count())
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
            tmp.sync_all()?;
        }

        fs::rename(&tmp_path, &self.path)?;
        let file = OpenOptions::new().read(true).write(true).open(&self.path)?;
        let new_len = file.metadata()?.len();
        self.file = file;
        self.valid_len = new_len;
        self.committed_records = self.live_record_count();
        Ok(new_len)
    }
}
