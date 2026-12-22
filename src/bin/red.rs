use std::env;
use std::fs;
use std::path::PathBuf;
use std::process;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use red_compiler::{
    install_shutdown_signal_flag, load_ruby_file, load_ruby_file_with_pkgs, pack_ruby_file,
    reload_ruby_file_if_changed, reload_ruby_file_if_changed_with_pkgs, run_ruby_main, ActorId,
    ActorSystem, CoatQuality, DetachedValue, NodeConfig, PortPoolConfig, RedPkg, RED_NIL,
};

static SERVE_STOP: AtomicBool = AtomicBool::new(false);

fn print_usage() {
    eprintln!(
        "red — Standalone RedActor + red.dust Ruby runtime (zero CRuby dependency)\n\
         \n\
         USAGE:\n\
         \tred run [--slab <path>] [--pkg <lib.red.pkg>]... [--workers <n>] [--timeout-ms <ms>] [--port <spec>] [--port-timeout-ms <ms>] [--node <name> --cookie <secret> --node-listen <addr> --node-cert <pem> --node-key <pem> [--connect <addr>]...] [--serve] [--watch] <file.rb>\n\
         \tred build [--slab <path>] <file.rb>\n\
         \tred pack [--name <name>] [-o <out.red.pkg>] <file.rb>\n\
         \n\
         OPTIONS:\n\
         \t--slab <path>              Path to red.dust cache (default: <file.rb>.red.dust)\n\
         \t--pkg <lib.red.pkg>        Link portable .red.pkg library (repeatable)\n\
         \t-o, --out <path>           Output path for `red pack` (default: <file.rb>.red.pkg)\n\
         \t--name <name>              Package name for `red pack`\n\
         \t--workers <n>              Scheduler worker threads (1..=16, default: 4)\n\
         \t--timeout-ms <ms>          Idle wait timeout for run mode (default: 5000)\n\
         \t--max-heap-objects <n>     Per-actor heap object limit (default: 2097152)\n\
         \t--port <name>=<n>:<p>[:a]  Register supervised Brick 3 Port pool (repeatable)\n\
         \t--port-timeout-ms <ms>     Default Port RPC deadline in ms (default: 3000)\n\
         \t--node <name>              Enable distributed cluster node over TLS\n\
         \t--cookie <secret>          Cluster shared authentication cookie\n\
         \t--node-listen <addr>       Cluster TLS listener address (e.g. 127.0.0.1:4369)\n\
         \t--node-cert <pem>          Cluster node TLS certificate PEM path\n\
         \t--node-key <pem>           Cluster node TLS private key PEM path\n\
         \t--connect <addr>           Connect to remote peer node TLS address (repeatable)\n\
         \t--serve                    Keep runtime alive serving async kqueue/epoll I/O\n\
         \t--watch                    Live hot-reload modified .rb functions during --serve\n"
    );
}

fn parse_port_spec(spec: &str, timeout_ms: u64) -> Result<PortPoolConfig, String> {
    let Some((name, rhs)) = spec.split_once('=') else {
        return Err(format!(
            "invalid --port '{spec}', expected <name>=<size>:<program>[:<arg>...]"
        ));
    };
    let name = name.trim();
    if name.is_empty() {
        return Err(format!("empty pool name in --port '{spec}'"));
    }
    let mut parts = rhs.split(':');
    let Some(size_s) = parts.next() else {
        return Err(format!("missing pool size in --port '{spec}'"));
    };
    let pool_size = size_s
        .parse::<usize>()
        .ok()
        .filter(|&n| n >= 1)
        .ok_or_else(|| format!("invalid pool size '{size_s}' in --port '{spec}'"))?;
    let Some(program) = parts.next().filter(|p| !p.is_empty()) else {
        return Err(format!("missing worker program in --port '{spec}'"));
    };
    let args: Vec<String> = parts.map(|s| s.to_string()).collect();
    Ok(PortPoolConfig {
        name: name.to_string(),
        program: program.to_string(),
        args,
        env: Vec::new(),
        pool_size,
        default_timeout_ms: timeout_ms.max(1),
        max_restarts: 16,
    })
}

enum Cmd {
    Run {
        file: PathBuf,
        slab: PathBuf,
        pkgs: Vec<PathBuf>,
        workers: usize,
        timeout_ms: u64,
        max_heap_objects: Option<usize>,
        serve: bool,
        watch: bool,
        ports: Vec<PortPoolConfig>,
        node: Option<NodeConfig>,
        connect: Vec<String>,
    },
    Build {
        file: PathBuf,
        slab: PathBuf,
    },
    Pack {
        file: PathBuf,
        out: PathBuf,
        name: String,
    },
}

fn parse_args() -> Result<Cmd, String> {
    let mut args = env::args().skip(1);
    let Some(sub) = args.next() else {
        return Err("missing subcommand".to_string());
    };
    if matches!(sub.as_str(), "--help" | "-h" | "help") {
        print_usage();
        process::exit(0);
    }

    let mut slab: Option<PathBuf> = None;
    let mut pkgs: Vec<PathBuf> = Vec::new();
    let mut out_path: Option<PathBuf> = None;
    let mut pkg_name: Option<String> = None;
    let mut workers: usize = 4;
    let mut timeout_ms: u64 = 5000;
    let mut max_heap_objects: Option<usize> = None;
    let mut port_timeout_ms: u64 = 3000;
    let mut port_specs: Vec<String> = Vec::new();
    let mut serve = false;
    let mut watch = false;
    let mut node_name: Option<String> = None;
    let mut node_cookie: Option<String> = None;
    let mut node_listen: Option<String> = None;
    let mut node_cert: Option<String> = None;
    let mut node_key: Option<String> = None;
    let mut connect: Vec<String> = Vec::new();
    let mut file: Option<PathBuf> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                print_usage();
                process::exit(0);
            }
            "--slab" => {
                let p = args
                    .next()
                    .ok_or_else(|| "--slab requires a path".to_string())?;
                slab = Some(PathBuf::from(p));
            }
            "--pkg" => {
                let p = args
                    .next()
                    .ok_or_else(|| "--pkg requires a .red.pkg path".to_string())?;
                pkgs.push(PathBuf::from(p));
            }
            "-o" | "--out" => {
                let p = args
                    .next()
                    .ok_or_else(|| "--out requires a path".to_string())?;
                out_path = Some(PathBuf::from(p));
            }
            "--name" => {
                let n = args
                    .next()
                    .ok_or_else(|| "--name requires a package name".to_string())?;
                pkg_name = Some(n);
            }
            "--workers" => {
                let n = args
                    .next()
                    .ok_or_else(|| "--workers requires a count".to_string())?;
                workers = n
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --workers value '{n}'"))?;
            }
            "--timeout-ms" => {
                let ms = args
                    .next()
                    .ok_or_else(|| "--timeout-ms requires milliseconds".to_string())?;
                timeout_ms = ms
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --timeout-ms value '{ms}'"))?;
            }
            "--max-heap-objects" => {
                let n = args
                    .next()
                    .ok_or_else(|| "--max-heap-objects requires an integer".to_string())?;
                let parsed = n
                    .parse::<usize>()
                    .ok()
                    .filter(|&v| v >= 1)
                    .ok_or_else(|| format!("invalid --max-heap-objects value '{n}'"))?;
                max_heap_objects = Some(parsed);
            }
            "--port" => {
                let spec = args.next().ok_or_else(|| {
                    "--port requires <name>=<size>:<program>[:<arg>...]".to_string()
                })?;
                port_specs.push(spec);
            }
            "--port-timeout-ms" => {
                let ms = args
                    .next()
                    .ok_or_else(|| "--port-timeout-ms requires milliseconds".to_string())?;
                port_timeout_ms = ms
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --port-timeout-ms value '{ms}'"))?;
            }
            "--node" => {
                let n = args
                    .next()
                    .ok_or_else(|| "--node requires a node name".to_string())?;
                node_name = Some(n);
            }
            "--cookie" => {
                let c = args
                    .next()
                    .ok_or_else(|| "--cookie requires a cluster secret".to_string())?;
                node_cookie = Some(c);
            }
            "--node-listen" => {
                let a = args
                    .next()
                    .ok_or_else(|| "--node-listen requires an address".to_string())?;
                node_listen = Some(a);
            }
            "--node-cert" => {
                let p = args
                    .next()
                    .ok_or_else(|| "--node-cert requires a PEM path".to_string())?;
                node_cert = Some(p);
            }
            "--node-key" => {
                let p = args
                    .next()
                    .ok_or_else(|| "--node-key requires a key PEM path".to_string())?;
                node_key = Some(p);
            }
            "--connect" => {
                let a = args
                    .next()
                    .ok_or_else(|| "--connect requires a peer address".to_string())?;
                connect.push(a);
            }
            "--serve" => {
                serve = true;
            }
            "--watch" => {
                watch = true;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option '{other}'"));
            }
            other => {
                if file.is_some() {
                    return Err(format!("unexpected extra argument '{other}'"));
                }
                file = Some(PathBuf::from(other));
            }
        }
    }

    let file = file.ok_or_else(|| "missing <file.rb> argument".to_string())?;
    let slab = slab.unwrap_or_else(|| {
        let mut p = file.as_os_str().to_os_string();
        p.push(".red.dust");
        PathBuf::from(p)
    });

    let mut ports = Vec::with_capacity(port_specs.len());
    for spec in &port_specs {
        ports.push(parse_port_spec(spec, port_timeout_ms)?);
    }

    let node = if let Some(name) = node_name {
        let cookie =
            node_cookie.ok_or_else(|| "--cookie is required when --node is set".to_string())?;
        let listen_addr = node_listen
            .ok_or_else(|| "--node-listen is required when --node is set".to_string())?;
        let cert_path =
            node_cert.ok_or_else(|| "--node-cert is required when --node is set".to_string())?;
        let key_path =
            node_key.ok_or_else(|| "--node-key is required when --node is set".to_string())?;
        Some(NodeConfig::new(
            name,
            cookie,
            listen_addr,
            cert_path,
            key_path,
        ))
    } else {
        if node_cookie.is_some()
            || node_listen.is_some()
            || node_cert.is_some()
            || node_key.is_some()
            || !connect.is_empty()
        {
            return Err(
                "--cookie/--node-listen/--node-cert/--node-key/--connect require --node"
                    .to_string(),
            );
        }
        None
    };

    if watch && !serve {
        return Err("--watch requires --serve".to_string());
    }

    match sub.as_str() {
        "run" => Ok(Cmd::Run {
            file,
            slab,
            pkgs,
            workers,
            timeout_ms,
            max_heap_objects,
            serve,
            watch,
            ports,
            node,
            connect,
        }),
        "build" => Ok(Cmd::Build { file, slab }),
        "pack" => {
            let out = out_path.unwrap_or_else(|| {
                let mut p = file.as_os_str().to_os_string();
                p.push(".red.pkg");
                PathBuf::from(p)
            });
            let name = pkg_name.unwrap_or_else(|| {
                file.file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("pkg")
                    .to_string()
            });
            Ok(Cmd::Pack { file, out, name })
        }
        other => Err(format!("unknown subcommand '{other}'")),
    }
}

fn main() {
    let cmd = match parse_args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            print_usage();
            process::exit(2);
        }
    };

    match cmd {
        Cmd::Build { file, slab } => {
            let sys = ActorSystem::open(&slab, 512, 4 * 1024 * 1024, 1, 2000).unwrap_or_else(|e| {
                eprintln!("error opening {}: {e}", slab.display());
                process::exit(1);
            });
            let t0 = Instant::now();
            let prog = load_ruby_file(&sys, &file, CoatQuality::Sealed).unwrap_or_else(|e| {
                let msg = e.to_string();
                if msg.starts_with("error[") || msg.contains("\x1b[1;31merror[") {
                    eprintln!("{msg}");
                } else {
                    eprintln!("compile error: {msg}");
                }
                process::exit(1);
            });
            let elapsed = t0.elapsed();
            let bytes = fs::metadata(&slab).map(|m| m.len()).unwrap_or(0);
            eprintln!(
                "[red build] slab={} slots={} cold={} warm={} size={}B time={:.2?}",
                slab.display(),
                prog.slot_names.len(),
                prog.cold_compiled,
                prog.warm_hits,
                bytes,
                elapsed
            );
        }
        Cmd::Pack { file, out, name } => {
            let t0 = Instant::now();
            let pkg = pack_ruby_file(&file, &name).unwrap_or_else(|e| {
                eprintln!("pack error: {e}");
                process::exit(1);
            });
            pkg.save(&out).unwrap_or_else(|e| {
                eprintln!("error writing {}: {e}", out.display());
                process::exit(1);
            });
            let bytes = fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
            let reloc_count: usize = pkg.functions.iter().map(|f| f.relocations.len()).sum();
            eprintln!(
                "[red pack] name={} out={} fns={} relocs={} size={}B time={:.2?}",
                pkg.name,
                out.display(),
                pkg.functions.len(),
                reloc_count,
                bytes,
                t0.elapsed()
            );
        }
        Cmd::Run {
            file,
            slab,
            pkgs,
            workers,
            timeout_ms,
            max_heap_objects,
            serve,
            watch,
            ports,
            node,
            connect,
        } => {
            let sys =
                ActorSystem::open(&slab, 512, 4 * 1024 * 1024, workers, 2000).unwrap_or_else(|e| {
                    eprintln!("error opening {}: {e}", slab.display());
                    process::exit(1);
                });
            if let Some(limit) = max_heap_objects {
                sys.set_max_heap_objects(limit);
            }
            if let Some(cfg) = node {
                let nname = cfg.name.clone();
                let addr = sys.start_node(cfg).unwrap_or_else(|e| {
                    eprintln!("error starting cluster node '{nname}': {e}");
                    process::exit(1);
                });
                eprintln!("[red node] name={nname} listen={addr}");
                for peer in &connect {
                    match sys.connect_node(peer) {
                        Ok(pname) => eprintln!("[red node] connected peer={pname} addr={peer}"),
                        Err(e) => {
                            eprintln!("error connecting to peer '{peer}': {e}");
                            process::exit(1);
                        }
                    }
                }
            }
            for cfg in ports {
                let pname = cfg.name.clone();
                if let Err(e) = sys.register_port_pool(cfg) {
                    eprintln!("error starting port pool '{pname}': {e}");
                    process::exit(1);
                }
            }
            let t0 = Instant::now();
            let mut loaded_pkgs: Vec<RedPkg> = Vec::new();
            let prog = if pkgs.is_empty() {
                load_ruby_file(&sys, &file, CoatQuality::Sealed)
            } else {
                loaded_pkgs = pkgs
                    .iter()
                    .map(|p| {
                        let pkg = RedPkg::load(p).unwrap_or_else(|e| {
                            eprintln!("error loading pkg {}: {e}", p.display());
                            process::exit(1);
                        });
                        eprintln!(
                            "[red pkg] loaded name={} fns={}",
                            pkg.name,
                            pkg.functions.len()
                        );
                        pkg
                    })
                    .collect();
                load_ruby_file_with_pkgs(&sys, &file, &loaded_pkgs, CoatQuality::Sealed)
            }
            .unwrap_or_else(|e| {
                let msg = e.to_string();
                if msg.starts_with("error[") || msg.contains("\x1b[1;31merror[") {
                    eprintln!("{msg}");
                } else {
                    eprintln!("compile error: {msg}");
                }
                process::exit(1);
            });
            let load_time = t0.elapsed();
            eprintln!(
                "[red run] slab={} cold={} warm={} load={:.2?}",
                slab.display(),
                prog.cold_compiled,
                prog.warm_hits,
                load_time
            );

            if serve {
                install_shutdown_signal_flag(&SERVE_STOP);
                let pid = sys.spawn(prog.entry_slot, RED_NIL);
                if !sys.send_detached(ActorId(0), pid, DetachedValue::Imm(RED_NIL)) {
                    eprintln!("error starting serve actor");
                    process::exit(1);
                }
                let _ = sys.wait_idle(Duration::from_millis(timeout_ms));
                eprintln!(
                    "[red serve] reactor running (watch={}, Ctrl-C or SIGTERM to drain)",
                    watch
                );
                let mut last_poll = Instant::now();
                while !SERVE_STOP.load(Ordering::Acquire) {
                    if watch && last_poll.elapsed() >= Duration::from_millis(100) {
                        last_poll = Instant::now();
                        let rt0 = Instant::now();
                        let reload_res = if loaded_pkgs.is_empty() {
                            reload_ruby_file_if_changed(&sys, &file, CoatQuality::Sealed)
                        } else {
                            reload_ruby_file_if_changed_with_pkgs(
                                &sys,
                                &file,
                                &loaded_pkgs,
                                CoatQuality::Sealed,
                            )
                        };
                        match reload_res {
                            Ok(Some(updated)) => {
                                eprintln!(
                                    "[red watch] reloaded cold={} warm={} time={:.2?}",
                                    updated.cold_compiled,
                                    updated.warm_hits,
                                    rt0.elapsed()
                                );
                            }
                            Ok(None) => {}
                            Err(e) => {
                                eprintln!("[red watch] reload skipped: {e}");
                            }
                        }
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                eprintln!("[red serve] shutdown signal received, draining...");
                let drained = sys.graceful_shutdown(Duration::from_secs(5));
                eprintln!("[red serve] drained cleanly={drained}");
                drop(sys);
                process::exit(0);
            } else {
                let out = run_ruby_main(
                    &sys,
                    &prog,
                    DetachedValue::Imm(RED_NIL),
                    Duration::from_millis(timeout_ms),
                )
                .unwrap_or_else(|e| {
                    let msg = e.to_string();
                    if msg.starts_with("error[") || msg.contains("\x1b[1;31merror[") {
                        eprintln!("{msg}");
                    } else {
                        eprintln!("runtime error: {msg}");
                    }
                    process::exit(1);
                });
                if out != DetachedValue::Imm(RED_NIL) {
                    println!("{}", out.display_string());
                }
            }
        }
    }
}
