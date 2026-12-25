//! P5-SEC-22a: the binary opens no network socket (SECURITY.md, "No
//! network"), and two checks fail when a change would make it open one.
//!
//! - `deny.toml` bans by name the crates that open network sockets or speak
//!   over them: the HTTP clients and servers, libcurl, the TLS stacks,
//!   HTTP/2, socket2 and tokio. `just deny` fails when one enters the
//!   dependency graph of what duscope builds, and a test here keeps each
//!   name on that list.
//! - The duscope binary of this build imports no call that opens a socket,
//!   gives one an address or takes connections on one, and none that
//!   resolves a name. Duscope's own code, std (`std::net` needs no
//!   dependency) and the crates it is built from make those calls through
//!   the C library, whose calls a binary linked against it imports by name:
//!   `nm` lists them. The sockets the binary does open are pairs of
//!   Unix-domain sockets connected only to each other (`socketpair`), and
//!   the calls that move data on a socket stay allowed. They act on a socket
//!   a refused call or `socketpair` made, or on one the process was given:
//!   inherited from its parent, or received from another process over a
//!   Unix-domain socket. A socket given to the process is outside what this
//!   check can see, since `write` alone moves data on it. crossterm's
//!   SIGWINCH handler wakes its event reader through a pair (`send`), and on
//!   Linux std's `Command::spawn` holds the code that passes a pidfd through
//!   one (`sendmsg`, `recvmsg`, `recv`).
//!
//! `just test` checks the debug binary, on macOS and on Linux. Today it
//! holds every socket call the release binary can make: no code is built
//! only without debug assertions, the release profile's link-time
//! optimisation only takes code out, and the optimiser adds memory routines
//! alone (the release binary imports macOS's `memset_pattern16`, the debug
//! one does not). A call built only into the release binary would pass that
//! check, so `just platform-tests` (CI's platform job) checks the release
//! binary too, whose stripped symbol table keeps its imports, and `just
//! pixels` the binary built with the `pixels` feature.
//!
//! Not seen: a system call made without the C library (`libc::syscall`, or
//! rustix's own Linux backend, whose `net` feature no crate turns on), a
//! call looked up by name while the binary runs (`dlsym`, `objc_getClass`),
//! and a program the binary starts. A binary that links the C library
//! statically, as the Linux release archives (musl) do, imports none of its
//! calls: the test refuses such a binary rather than pass it.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use duscope_testkit::TestEnv;

/// The crates `deny.toml` bans for the network: HTTP clients and servers,
/// libcurl and its bindings, the TLS stacks, HTTP/2, the socket crate, and
/// the asynchronous runtime with its network types.
const NETWORK_CRATES: [&str; 14] = [
    "reqwest",
    "hyper",
    "h2",
    "ureq",
    "minreq",
    "isahc",
    "attohttpc",
    "curl",
    "curl-sys",
    "openssl",
    "native-tls",
    "rustls",
    "socket2",
    "tokio",
];

/// The C library's calls that open a socket other than a local pair, give
/// one an address or a peer, or take connections on one, and those that
/// resolve a name, as [`c_name`] spells an import, less any leading `_`
/// (glibc also exports `connect` as `__connect`). The data calls (`send`,
/// `recv`, `sendmsg`, `sendto` and the rest) and `socketpair` are not among
/// them.
const SOCKET_CALLS: [&str; 19] = [
    "socket",
    "connect",
    "connectx",
    "bind",
    "listen",
    "accept",
    "accept4",
    "getaddrinfo",
    "freeaddrinfo",
    "gai_strerror",
    "getnameinfo",
    "gethostbyname",
    "gethostbyname2",
    "gethostbyname_r",
    "gethostbyname2_r",
    "gethostbyaddr",
    "gethostbyaddr_r",
    "getservbyname",
    "getservbyport",
];

/// The beginnings of the other socket and resolver calls: the C library's
/// resolver (`res_query`; glibc's `__res_init`, which std calls after a
/// failed lookup; macOS's `res_9_init`), DNS Service Discovery, and macOS's
/// Network and `CFNetwork` frameworks.
const SOCKET_PREFIXES: [&str; 9] = [
    "res_",
    "__res_",
    "DNSService",
    "nw_",
    "CFSocket",
    "CFStreamCreatePairWithSocket",
    "CFHost",
    "CFNetService",
    "CFHTTP",
];

/// The crate names on `deny.toml`'s `[bans] deny` list that carry a reason.
fn banned() -> BTreeSet<String> {
    let top = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let deny = fs::read_to_string(top.join("deny.toml")).unwrap();
    deny.lines()
        .skip_while(|line| line.trim() != "deny = [")
        .take_while(|line| line.trim() != "]")
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("{ crate = \"")?;
            let (name, rest) = rest.split_once('"')?;
            rest.contains("reason = \"").then(|| name.to_owned())
        })
        .collect()
}

/// A symbol's name as the C library spells it: without the `_` macOS puts
/// before every C name, and without the variant macOS adds after a `$`
/// (`_connect$NOCANCEL`) or the version glibc adds after an `@`
/// (`connect@GLIBC_2.2.5`).
fn c_name(symbol: &str, macos: bool) -> &str {
    let name = if macos {
        symbol.strip_prefix('_').unwrap_or(symbol)
    } else {
        symbol
    };
    name.split(['$', '@']).next().unwrap_or(name)
}

/// Whether `name`, spelled as [`c_name`] spells it, is a call the binary
/// must not import.
fn is_socket_call(name: &str) -> bool {
    SOCKET_CALLS.contains(&name.trim_start_matches('_'))
        || SOCKET_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// The calls `bin` imports, spelled as [`c_name`] spells them: its undefined
/// symbols, which `nm` reads from the symbol table on macOS (stripping keeps
/// them there) and from the dynamic one on Linux.
fn imports(env: &TestEnv, bin: &Path) -> BTreeSet<String> {
    let macos = cfg!(target_os = "macos");
    let mut nm = env.command("nm");
    if !macos {
        nm.arg("-D");
    }
    let out = nm
        .args(["-u", "-P"])
        .arg(bin)
        .output()
        .unwrap_or_else(|e| panic!("nm (Xcode's command line tools; binutils on Linux): {e}"));
    assert!(
        out.status.success(),
        "nm -u {}: {:?} {}",
        bin.display(),
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(|symbol| c_name(symbol, macos).to_owned())
        .collect()
}

#[test]
fn p5_sec_22a_cargo_deny_bans_the_network_crates() {
    let banned = banned();
    let missing: Vec<&str> = NETWORK_CRATES
        .into_iter()
        .filter(|name| !banned.contains(*name))
        .collect();
    assert!(
        missing.is_empty(),
        "deny.toml's [bans] deny list, each entry with its reason, lacks {missing:?}"
    );
}

#[test]
fn p5_sec_22a_each_platforms_spelling_of_an_import_names_its_call() {
    for (symbol, macos, call) in [
        ("_connect$NOCANCEL", true, "connect"),
        ("_getaddrinfo", true, "getaddrinfo"),
        ("_res_9_query", true, "res_9_query"),
        ("_socketpair", true, "socketpair"),
        ("dyld_stub_binder", true, "dyld_stub_binder"),
        ("connect@GLIBC_2.2.5", false, "connect"),
        ("__res_init@GLIBC_2.2.5", false, "__res_init"),
        ("socketpair@@GLIBC_2.2.5", false, "socketpair"),
        ("send", false, "send"),
    ] {
        assert_eq!(c_name(symbol, macos), call, "{symbol}");
    }
    for call in [
        "socket",
        "connect",
        "__connect",
        "bind",
        "listen",
        "accept4",
        "getaddrinfo",
        "res_9_query",
        "__res_init",
        "nw_connection_create",
        "CFSocketCreate",
    ] {
        assert!(is_socket_call(call), "{call} is refused");
    }
    // A local pair, the calls that move data on a socket, and the calls that
    // are not about sockets at all.
    for call in [
        "socketpair",
        "send",
        "recv",
        "sendmsg",
        "recvmsg",
        "sendto",
        "write",
        "select",
        "poll",
        "sendfile",
    ] {
        assert!(!is_socket_call(call), "{call} is not refused");
    }
}

#[test]
fn p5_sec_22a_the_binary_imports_no_network_socket_or_resolver_call() {
    let env = TestEnv::new();
    let bin = Path::new(env!("CARGO_BIN_EXE_duscope"));
    let imports = imports(&env, bin);
    // A binary nm lists no import of (linked statically, or a listing it
    // could not read) would pass whatever it calls.
    assert!(
        imports.contains("write"),
        "nm lists no import of write in {}, so it would list no socket call either: {imports:?}",
        bin.display()
    );
    let calls: Vec<&String> = imports.iter().filter(|name| is_socket_call(name)).collect();
    assert!(
        calls.is_empty(),
        "{} imports calls that open, address or accept a socket, or resolve a name: \
         {calls:?}; the binary opens no network socket (SECURITY.md, \"No network\")",
        bin.display()
    );
}

/// The release binary's check, which `just platform-tests` runs: a call
/// built only without debug assertions is in no debug binary.
#[test]
#[ignore = "checks the release binary; just platform-tests, DUSCOPE_TEST_PLATFORM=1"]
fn p5_sec_22b_the_release_binary_imports_no_network_socket_or_resolver_call() {
    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
        eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
        return;
    }
    if cfg!(debug_assertions) {
        duscope_testkit::skip(
            "this build's binary is the debug one, which p5_sec_22a_ checks: run this in \
             release, as just platform-tests does",
        );
        return;
    }
    p5_sec_22a_the_binary_imports_no_network_socket_or_resolver_call();
}
