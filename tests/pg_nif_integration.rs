use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use red_compiler::{
    load_ruby_program, run_ruby_main, ActorSystem, CoatQuality, DetachedValue, RedValue, RED_NIL,
    RED_TRUE,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("red_m22_{}_{}_{}", name, std::process::id(), id));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).expect("mkdir");
        Self(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// Compact pure-Rust SHA-256 / HMAC-SHA256 / PBKDF2-SHA256 for MockPgServer SCRAM auth.
mod test_scram {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    pub fn sha256(data: &[u8]) -> [u8; 32] {
        let mut h: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ];
        let mut msg = data.to_vec();
        let bit_len = (data.len() as u64) * 8;
        msg.push(0x80);
        while msg.len() % 64 != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bit_len.to_be_bytes());
        for chunk in msg.chunks_exact(64) {
            let mut w = [0u32; 64];
            for i in 0..16 {
                w[i] = u32::from_be_bytes([
                    chunk[4 * i],
                    chunk[4 * i + 1],
                    chunk[4 * i + 2],
                    chunk[4 * i + 3],
                ]);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1);
            }
            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ ((!e) & g);
                let t1 = hh
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(K[i])
                    .wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let t2 = s0.wrapping_add(maj);
                hh = g;
                g = f;
                f = e;
                e = d.wrapping_add(t1);
                d = c;
                c = b;
                b = a;
                a = t1.wrapping_add(t2);
            }
            h[0] = h[0].wrapping_add(a);
            h[1] = h[1].wrapping_add(b);
            h[2] = h[2].wrapping_add(c);
            h[3] = h[3].wrapping_add(d);
            h[4] = h[4].wrapping_add(e);
            h[5] = h[5].wrapping_add(f);
            h[6] = h[6].wrapping_add(g);
            h[7] = h[7].wrapping_add(hh);
        }
        let mut out = [0u8; 32];
        for (i, w) in h.iter().enumerate() {
            out[4 * i..4 * i + 4].copy_from_slice(&w.to_be_bytes());
        }
        out
    }

    pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
        let mut k = [0u8; 64];
        if key.len() > 64 {
            let hk = sha256(key);
            k[..32].copy_from_slice(&hk);
        } else {
            k[..key.len()].copy_from_slice(key);
        }
        let mut ipad = [0x36u8; 64];
        let mut opad = [0x5cu8; 64];
        for i in 0..64 {
            ipad[i] ^= k[i];
            opad[i] ^= k[i];
        }
        let mut inner = Vec::with_capacity(64 + data.len());
        inner.extend_from_slice(&ipad);
        inner.extend_from_slice(data);
        let h_in = sha256(&inner);
        let mut outer = Vec::with_capacity(64 + 32);
        outer.extend_from_slice(&opad);
        outer.extend_from_slice(&h_in);
        sha256(&outer)
    }

    pub fn pbkdf2(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
        let mut msg = salt.to_vec();
        msg.extend_from_slice(&1u32.to_be_bytes());
        let mut u = hmac_sha256(password, &msg);
        let mut out = u;
        for _ in 1..iterations {
            u = hmac_sha256(password, &u);
            for j in 0..32 {
                out[j] ^= u[j];
            }
        }
        out
    }

    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    pub fn b64_encode(data: &[u8]) -> String {
        let mut out = String::new();
        for c in data.chunks(3) {
            let b0 = c[0] as u32;
            let b1 = if c.len() > 1 { c[1] as u32 } else { 0 };
            let b2 = if c.len() > 2 { c[2] as u32 } else { 0 };
            let v = (b0 << 16) | (b1 << 8) | b2;
            out.push(B64[((v >> 18) & 0x3F) as usize] as char);
            out.push(B64[((v >> 12) & 0x3F) as usize] as char);
            out.push(if c.len() > 1 {
                B64[((v >> 6) & 0x3F) as usize] as char
            } else {
                '='
            });
            out.push(if c.len() > 2 {
                B64[(v & 0x3F) as usize] as char
            } else {
                '='
            });
        }
        out
    }

    pub fn b64_decode(s: &str) -> Vec<u8> {
        let val = |b: u8| -> u8 {
            match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => 0,
            }
        };
        let mut out = Vec::new();
        for c in s.as_bytes().chunks_exact(4) {
            let v = ((val(c[0]) as u32) << 18)
                | ((val(c[1]) as u32) << 12)
                | ((val(c[2]) as u32) << 6)
                | (val(c[3]) as u32);
            out.push(((v >> 16) & 0xFF) as u8);
            if c[2] != b'=' {
                out.push(((v >> 8) & 0xFF) as u8);
            }
            if c[3] != b'=' {
                out.push((v & 0xFF) as u8);
            }
        }
        out
    }
}

#[derive(Clone, Copy)]
enum AuthMode {
    Trust,
    Cleartext,
    ScramSha256,
}

struct MockPgServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for MockPgServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn push_msg(buf: &mut Vec<u8>, tag: u8, payload: &[u8]) {
    buf.push(tag);
    buf.extend_from_slice(&((payload.len() + 4) as i32).to_be_bytes());
    buf.extend_from_slice(payload);
}

fn push_err(buf: &mut Vec<u8>, msg: &str) {
    let mut p = Vec::new();
    p.push(b'S');
    p.extend_from_slice(b"ERROR\0");
    p.push(b'M');
    p.extend_from_slice(msg.as_bytes());
    p.push(0);
    p.push(0);
    push_msg(buf, b'E', &p);
}

fn read_fe_msg(stream: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
    let mut hdr = [0u8; 5];
    stream.read_exact(&mut hdr).ok()?;
    let tag = hdr[0];
    let len = i32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]);
    let plen = (len - 4).max(0) as usize;
    let mut p = vec![0u8; plen];
    if plen > 0 {
        stream.read_exact(&mut p).ok()?;
    }
    Some((tag, p))
}

fn handle_mock_pg_conn(
    mut stream: TcpStream,
    auth: AuthMode,
    expected_user: &str,
    expected_pw: &str,
) {
    let mut len_buf = [0u8; 4];
    if stream.read_exact(&mut len_buf).is_err() {
        return;
    }
    let slen = i32::from_be_bytes(len_buf);
    if slen < 8 {
        return;
    }
    let mut sbody = vec![0u8; (slen - 4) as usize];
    if stream.read_exact(&mut sbody).is_err() {
        return;
    }

    // Parse startup user
    let mut user = String::new();
    let mut pos = 4usize;
    while pos < sbody.len() && sbody[pos] != 0 {
        let kend = sbody[pos..].iter().position(|&b| b == 0).unwrap_or(0) + pos;
        let k = String::from_utf8_lossy(&sbody[pos..kend]).into_owned();
        pos = kend + 1;
        let vend = sbody[pos..].iter().position(|&b| b == 0).unwrap_or(0) + pos;
        let v = String::from_utf8_lossy(&sbody[pos..vend]).into_owned();
        pos = vend + 1;
        if k == "user" {
            user = v;
        }
    }

    if user != expected_user {
        let mut out = Vec::new();
        push_err(&mut out, "unknown user");
        let _ = stream.write_all(&out);
        return;
    }

    let mut out = Vec::new();
    match auth {
        AuthMode::Trust => {
            push_msg(&mut out, b'R', &0i32.to_be_bytes());
        }
        AuthMode::Cleartext => {
            push_msg(&mut out, b'R', &3i32.to_be_bytes());
            let _ = stream.write_all(&out);
            let _ = stream.flush();
            out.clear();
            let Some((b'p', pw_raw)) = read_fe_msg(&mut stream) else {
                return;
            };
            let pw =
                String::from_utf8_lossy(pw_raw.strip_suffix(&[0]).unwrap_or(&pw_raw)).into_owned();
            if pw != expected_pw {
                push_err(&mut out, "password authentication failed");
                let _ = stream.write_all(&out);
                return;
            }
            push_msg(&mut out, b'R', &0i32.to_be_bytes());
        }
        AuthMode::ScramSha256 => {
            let mut r_init = 10i32.to_be_bytes().to_vec();
            r_init.extend_from_slice(b"SCRAM-SHA-256\0\0");
            push_msg(&mut out, b'R', &r_init);
            let _ = stream.write_all(&out);
            let _ = stream.flush();
            out.clear();

            let Some((b'p', sasl_init)) = read_fe_msg(&mut stream) else {
                return;
            };
            let z1 = sasl_init.iter().position(|&b| b == 0).unwrap();
            let c_first_len = i32::from_be_bytes([
                sasl_init[z1 + 1],
                sasl_init[z1 + 2],
                sasl_init[z1 + 3],
                sasl_init[z1 + 4],
            ]) as usize;
            let c_first = std::str::from_utf8(&sasl_init[z1 + 5..z1 + 5 + c_first_len]).unwrap();
            let bare = c_first.strip_prefix("n,,").unwrap();
            let c_nonce = bare.split(',').find_map(|p| p.strip_prefix("r=")).unwrap();

            let s_nonce = format!("{c_nonce}srv77");
            let salt = b"pg_test_salt_16b";
            let iters = 32u32;
            let server_first = format!("r={s_nonce},s={},i={iters}", test_scram::b64_encode(salt));

            let mut r_cont = 11i32.to_be_bytes().to_vec();
            r_cont.extend_from_slice(server_first.as_bytes());
            push_msg(&mut out, b'R', &r_cont);
            let _ = stream.write_all(&out);
            let _ = stream.flush();
            out.clear();

            let Some((b'p', sasl_resp)) = read_fe_msg(&mut stream) else {
                return;
            };
            let c_final = std::str::from_utf8(&sasl_resp).unwrap();
            let (no_proof, proof_part) = c_final.rsplit_once(",p=").unwrap();
            let got_proof = test_scram::b64_decode(proof_part);

            let salted = test_scram::pbkdf2(expected_pw.as_bytes(), salt, iters);
            let client_key = test_scram::hmac_sha256(&salted, b"Client Key");
            let stored_key = test_scram::sha256(&client_key);
            let auth_msg = format!("{bare},{server_first},{no_proof}");
            let client_sig = test_scram::hmac_sha256(&stored_key, auth_msg.as_bytes());
            let mut expected_proof = [0u8; 32];
            for k in 0..32 {
                expected_proof[k] = client_key[k] ^ client_sig[k];
            }
            if got_proof != expected_proof {
                push_err(&mut out, "SCRAM-SHA-256 authentication failed");
                let _ = stream.write_all(&out);
                return;
            }
            let server_key = test_scram::hmac_sha256(&salted, b"Server Key");
            let srv_sig = test_scram::hmac_sha256(&server_key, auth_msg.as_bytes());
            let srv_final = format!("v={}", test_scram::b64_encode(&srv_sig));
            let mut r_fin = 12i32.to_be_bytes().to_vec();
            r_fin.extend_from_slice(srv_final.as_bytes());
            push_msg(&mut out, b'R', &r_fin);
            push_msg(&mut out, b'R', &0i32.to_be_bytes());
        }
    }

    push_msg(&mut out, b'S', b"server_version\016.2\0");
    push_msg(&mut out, b'Z', b"I");
    let _ = stream.write_all(&out);
    let _ = stream.flush();

    let mut cur_sql = String::new();
    let mut cur_params: Vec<Option<String>> = Vec::new();

    loop {
        let Some((tag, payload)) = read_fe_msg(&mut stream) else {
            break;
        };
        match tag {
            b'X' => break,
            b'Q' => {
                let sql = String::from_utf8_lossy(payload.strip_suffix(&[0]).unwrap_or(&payload))
                    .into_owned();
                let mut resp = Vec::new();
                if sql.contains("FAIL_SQL") {
                    push_err(&mut resp, "syntax error at FAIL_SQL");
                } else {
                    push_msg(&mut resp, b'C', b"CREATE TABLE\0");
                }
                push_msg(&mut resp, b'Z', b"I");
                let _ = stream.write_all(&resp);
                let _ = stream.flush();
            }
            b'P' => {
                let s0 = payload.iter().position(|&b| b == 0).unwrap_or(0);
                let rest = &payload[s0 + 1..];
                let s1 = rest.iter().position(|&b| b == 0).unwrap_or(0);
                cur_sql = String::from_utf8_lossy(&rest[..s1]).into_owned();
            }
            b'B' => {
                cur_params.clear();
                let p0 = payload.iter().position(|&b| b == 0).unwrap_or(0) + 1;
                let p1 = payload[p0..].iter().position(|&b| b == 0).unwrap_or(0) + p0 + 1;
                let nfmt = i16::from_be_bytes([payload[p1], payload[p1 + 1]]) as usize;
                let mut off = p1 + 2 + nfmt * 2;
                let np = i16::from_be_bytes([payload[off], payload[off + 1]]) as usize;
                off += 2;
                for _ in 0..np {
                    let flen = i32::from_be_bytes([
                        payload[off],
                        payload[off + 1],
                        payload[off + 2],
                        payload[off + 3],
                    ]);
                    off += 4;
                    if flen < 0 {
                        cur_params.push(None);
                    } else {
                        let ul = flen as usize;
                        cur_params.push(Some(
                            String::from_utf8_lossy(&payload[off..off + ul]).into_owned(),
                        ));
                        off += ul;
                    }
                }
            }
            b'D' | b'E' => {}
            b'S' => {
                let mut resp = Vec::new();
                if cur_sql.contains("FAIL_SQL") {
                    push_err(&mut resp, "relation does not exist: FAIL_SQL");
                    push_msg(&mut resp, b'Z', b"I");
                    let _ = stream.write_all(&resp);
                    let _ = stream.flush();
                    continue;
                }
                if cur_sql.contains("SLOW_SQL") {
                    thread::sleep(Duration::from_millis(80));
                    let mut td = Vec::new();
                    td.extend_from_slice(&1i16.to_be_bytes());
                    td.extend_from_slice(b"idx\0");
                    td.extend_from_slice(&0i32.to_be_bytes());
                    td.extend_from_slice(&0i16.to_be_bytes());
                    td.extend_from_slice(&20u32.to_be_bytes()); // INT8
                    td.extend_from_slice(&8i16.to_be_bytes());
                    td.extend_from_slice(&(-1i32).to_be_bytes());
                    td.extend_from_slice(&0i16.to_be_bytes());
                    push_msg(&mut resp, b'T', &td);

                    let val = cur_params.first().and_then(|o| o.as_deref()).unwrap_or("0");
                    let mut dr = Vec::new();
                    dr.extend_from_slice(&1i16.to_be_bytes());
                    dr.extend_from_slice(&(val.len() as i32).to_be_bytes());
                    dr.extend_from_slice(val.as_bytes());
                    push_msg(&mut resp, b'D', &dr);
                    push_msg(&mut resp, b'C', b"SELECT 1\0");
                    push_msg(&mut resp, b'Z', b"I");
                    let _ = stream.write_all(&resp);
                    let _ = stream.flush();
                    continue;
                }

                // Echo 5 typed columns: (id INT8, price FLOAT8, active BOOL, empty TEXT/NULL, label TEXT)
                push_msg(&mut resp, b'1', &[]);
                push_msg(&mut resp, b'2', &[]);

                let meta: [(&str, u32); 5] = [
                    ("id", 20),
                    ("price", 701),
                    ("active", 16),
                    ("note", 25),
                    ("label", 25),
                ];
                let mut td = Vec::new();
                td.extend_from_slice(&(meta.len() as i16).to_be_bytes());
                for (name, oid) in meta {
                    td.extend_from_slice(name.as_bytes());
                    td.push(0);
                    td.extend_from_slice(&0i32.to_be_bytes());
                    td.extend_from_slice(&0i16.to_be_bytes());
                    td.extend_from_slice(&oid.to_be_bytes());
                    td.extend_from_slice(&(-1i16).to_be_bytes());
                    td.extend_from_slice(&(-1i32).to_be_bytes());
                    td.extend_from_slice(&0i16.to_be_bytes());
                }
                push_msg(&mut resp, b'T', &td);

                let mut dr = Vec::new();
                dr.extend_from_slice(&(meta.len() as i16).to_be_bytes());
                for i in 0..5 {
                    let param = cur_params.get(i).and_then(|o| o.as_deref());
                    match (i, param) {
                        (_, None) => dr.extend_from_slice(&(-1i32).to_be_bytes()),
                        (2, Some("true")) => {
                            dr.extend_from_slice(&1i32.to_be_bytes());
                            dr.extend_from_slice(b"t");
                        }
                        (_, Some(s)) => {
                            dr.extend_from_slice(&(s.len() as i32).to_be_bytes());
                            dr.extend_from_slice(s.as_bytes());
                        }
                    }
                }
                push_msg(&mut resp, b'D', &dr);
                push_msg(&mut resp, b'C', b"SELECT 1\0");
                push_msg(&mut resp, b'Z', b"I");
                let _ = stream.write_all(&resp);
                let _ = stream.flush();
            }
            _ => {}
        }
    }
}

impl MockPgServer {
    fn start(auth: AuthMode, user: &'static str, pw: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock pg");
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            for conn in listener.incoming() {
                if stop_bg.load(Ordering::Acquire) {
                    break;
                }
                if let Ok(stream) = conn {
                    thread::spawn(move || handle_mock_pg_conn(stream, auth, user, pw));
                }
            }
        });
        Self {
            addr,
            stop,
            handle: Some(handle),
        }
    }
}

#[test]
fn test_pg_scram_sha256_auth_typed_params_and_error_recovery() {
    let srv = MockPgServer::start(AuthMode::ScramSha256, "alice", "s3cr3t");
    let dir = TempDir::new("scram");
    let slab = dir.0.join("scram.red.dust");
    let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 5000).expect("open");

    let src = format!(
        r#"
def main(state, msg)
  c = nif_call("pg_connect", ["postgres://alice:s3cr3t@127.0.0.1:{}/shop?driver=wire"])
  ex = nif_call("pg_exec", [c, "CREATE TABLE items (id INT8);"])
  rows = nif_call("pg_query", [c, "SELECT $1, $2, $3, $4, $5;", 42, 3.5, true, nil, "widget"])
  bad = nif_call("pg_query", [c, "SELECT * FROM FAIL_SQL;"])
  rows2 = nif_call("pg_query", [c, "SELECT $1, $2, $3, $4, $5;", 99, 1.25, false, nil, "recovered"])
  closed = nif_call("pg_close", [c])
  [ex, rows[0], bad["error"], rows2[0]["id"], rows2[0]["label"], closed]
end
"#,
        srv.addr.port()
    );

    let prog = load_ruby_program(&sys, &src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(5),
    )
    .expect("run");

    let DetachedValue::Array(items) = out else {
        panic!("expected array, got {out:?}");
    };
    assert_eq!(items.len(), 6);
    assert_eq!(
        items[0],
        DetachedValue::Imm(RedValue::from_symbol(red_compiler::intern_symbol("ok")).0)
    );

    let DetachedValue::Map(row) = &items[1] else {
        panic!("expected row Map, got {:?}", items[1]);
    };
    let get = |k: &str| {
        row.iter()
            .find(|(rk, _)| rk == &DetachedValue::Str(k.into()))
            .map(|(_, v)| v.clone())
            .unwrap()
    };
    assert_eq!(get("id"), DetachedValue::Imm(RedValue::from_int(42).0));
    assert_eq!(get("price"), DetachedValue::Float(3.5));
    assert_eq!(get("active"), DetachedValue::Imm(RED_TRUE));
    assert_eq!(get("note"), DetachedValue::Imm(RED_NIL));
    assert_eq!(get("label"), DetachedValue::Str("widget".into()));

    let DetachedValue::Str(err_s) = &items[2] else {
        panic!("expected error string, got {:?}", items[2]);
    };
    assert!(err_s.contains("FAIL_SQL"), "err_s={err_s}");
    assert_eq!(items[3], DetachedValue::Imm(RedValue::from_int(99).0));
    assert_eq!(items[4], DetachedValue::Str("recovered".into()));
    assert_eq!(items[5], DetachedValue::Imm(RED_TRUE));
}

#[test]
fn test_pg_pool_async_dirty_io_concurrent_actors_and_non_blocking_scheduler() {
    let srv = MockPgServer::start(AuthMode::Trust, "postgres", "");
    let dir = TempDir::new("pool");
    let slab = dir.0.join("pool.red.dust");
    let sys = ActorSystem::open(&slab, 64, 512 * 1024, 2, 5000).expect("open");

    let src = format!(
        r#"
def pg_worker(state, msg)
  if state.nil?
    pool = msg[0]
    idx = msg[1]
    parent = msg[2]
    nif_call_async("pg_pool_query", [pool, "SLOW_SQL", idx], :pg_done)
    return parent
  end
  rows = msg[1]
  send(state, rows[0]["idx"])
  state
end

def fast_compute(state, msg)
  acc = 0
  i = 0
  while i < 100
    acc += i
    i += 1
  end
  send(msg, ["fast", acc])
  acc
end

def collector(state, msg)
  if state.nil?
    pool = nif_call("pg_pool_open", ["postgres://postgres@127.0.0.1:{}/app?driver=wire", 3])
    fast = spawn(:fast_compute, self_pid)
    send(fast, self_pid)
    i = 1
    while i <= 9
      w = spawn(:pg_worker, nil)
      send(w, [pool, i, self_pid])
      i += 1
    end
    return {{ "pool" => pool, "events" => [], "sum" => 0 }}
  end

  if type_of(msg) == 8
    state["events"] << msg[0]
  else
    state["events"] << msg
    state["sum"] = state["sum"] + msg
  end
  state
end

def main(state, msg)
  self_pid
end
"#,
        srv.addr.port()
    );

    let prog = load_ruby_program(&sys, &src, CoatQuality::Sealed).expect("load");
    let collector_slot = prog
        .slot_names
        .iter()
        .position(|s| s == "collector")
        .expect("collector") as u32;
    let cid = sys.spawn(collector_slot, RED_NIL);
    let t0 = Instant::now();
    assert!(sys.send_detached(red_compiler::ActorId(0), cid, DetachedValue::Imm(RED_NIL)));
    assert!(sys.wait_idle(Duration::from_secs(10)));
    let elapsed = t0.elapsed();

    let out = sys.actor_detached_state(cid).expect("collector state");
    let DetachedValue::Map(m) = out else {
        panic!("expected map state, got {out:?}");
    };
    let events = m
        .iter()
        .find(|(k, _)| k == &DetachedValue::Str("events".into()))
        .map(|(_, v)| v.clone())
        .unwrap();
    let sum = m
        .iter()
        .find(|(k, _)| k == &DetachedValue::Str("sum".into()))
        .map(|(_, v)| v.clone())
        .unwrap();

    let DetachedValue::Array(ev_arr) = events else {
        panic!("expected events array");
    };
    assert_eq!(
        ev_arr.len(),
        10,
        "expected 1 fast + 9 pg replies, got {ev_arr:?}"
    );
    assert_eq!(
        ev_arr[0],
        DetachedValue::Str("fast".into()),
        "fast compute actor should finish before 80ms slow PG queries: {ev_arr:?}"
    );
    // sum(1..=9) = 45
    assert_eq!(sum, DetachedValue::Imm(RedValue::from_int(45).0));
    // 9 queries * 80ms across 2 Dirty-I/O workers / 3 pooled conns completes well under serial 720ms
    assert!(
        elapsed < Duration::from_millis(650),
        "expected concurrent Dirty-I/O execution under 650ms, took {elapsed:?}"
    );
}

#[test]
fn test_pg_kv_conninfo_and_cleartext_auth() {
    let srv = MockPgServer::start(AuthMode::Cleartext, "bob", "p w");
    let dir = TempDir::new("cleartext");
    let slab = dir.0.join("cleartext.red.dust");
    let sys = ActorSystem::open(&slab, 32, 256 * 1024, 2, 5000).expect("open");

    let src = format!(
        r#"
def main(state, msg)
  bad = nif_call("pg_connect", ["host=127.0.0.1 port={} user=bob password=wrong dbname=analytics driver=wire"])
  ok_conn = nif_call("pg_connect", ["host=127.0.0.1 port={} user=bob password='p w' dbname=analytics driver=wire"])
  rows = nif_call("pg_query", [ok_conn, "SELECT $1;", 7])
  nif_call("pg_close", [ok_conn])
  [bad["error"], rows[0]["id"]]
end
"#,
        srv.addr.port(),
        srv.addr.port()
    );

    let prog = load_ruby_program(&sys, &src, CoatQuality::Sealed).expect("load");
    let out = run_ruby_main(
        &sys,
        &prog,
        DetachedValue::Imm(RED_NIL),
        Duration::from_secs(5),
    )
    .expect("run");

    let DetachedValue::Array(items) = out else {
        panic!("expected array, got {out:?}");
    };
    let DetachedValue::Str(err_s) = &items[0] else {
        panic!("expected auth error string, got {:?}", items[0]);
    };
    assert!(
        err_s.contains("password authentication failed"),
        "err_s={err_s}"
    );
    assert_eq!(items[1], DetachedValue::Imm(RedValue::from_int(7).0));
}

#[test]
fn test_pg_driver_reporting_and_missing_libpq_error() {
    let dir = TempDir::new("driver");
    let slab = dir.0.join("driver.red.dust");
    let sys = ActorSystem::open(&slab, 32, 256 * 1024, 2, 5000).expect("open");

    let drv = sys
        .nif_call_sync("pg_driver", &[])
        .expect("pg_driver nif call");
    let DetachedValue::Str(drv_s) = drv else {
        panic!("expected string driver, got {drv:?}");
    };
    assert!(
        drv_s == "wire_v3" || drv_s == "libpq",
        "unexpected driver '{drv_s}'"
    );

    if drv_s == "wire_v3" {
        let src = r#"
def main(state, msg)
  c = nif_call("pg_connect", ["host=127.0.0.1 port=5432 user=postgres driver=libpq"])
  c["error"]
end
"#;
        let prog = load_ruby_program(&sys, src, CoatQuality::Sealed).expect("load");
        let out = run_ruby_main(
            &sys,
            &prog,
            DetachedValue::Imm(RED_NIL),
            Duration::from_secs(3),
        )
        .expect("run");
        let DetachedValue::Str(err_s) = out else {
            panic!("expected error string, got {out:?}");
        };
        assert!(err_s.contains("libpq"), "expected libpq error, got {err_s}");
    }
}
