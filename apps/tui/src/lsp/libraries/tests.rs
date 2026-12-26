//! RFC-0045 R3: the library locations from an injected environment (never the real `~/.cargo`), and the
//! canonical prefix match.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::Libraries;

fn libs(vars: &[(&str, &Path)]) -> Libraries {
    let map: HashMap<String, OsString> = vars
        .iter()
        .map(|(k, v)| (k.to_string(), v.as_os_str().to_owned()))
        .collect();
    Libraries::from_vars(|k| map.get(k).cloned())
}

fn mkdir(p: &Path) -> PathBuf {
    std::fs::create_dir_all(p).unwrap();
    std::fs::canonicalize(p).unwrap()
}

fn touch(p: &Path) -> PathBuf {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, "").unwrap();
    p.to_path_buf()
}

/// The tools' defaults under `HOME`: `~/.cargo/{registry,git}`, `~/.rustup/toolchains`, `~/go/pkg/mod`;
/// GOROOT only when set; a location that does not exist is none.
#[test]
fn defaults_come_from_home() {
    let d = crate::TestDir::new("lsp-libs-defaults");
    let home = d.join("home");
    let reg = mkdir(&home.join(".cargo/registry"));
    let git = mkdir(&home.join(".cargo/git"));
    let tc = mkdir(&home.join(".rustup/toolchains"));
    let gomod = mkdir(&home.join("go/pkg/mod"));
    let l = libs(&[("HOME", &home)]);
    assert_eq!(
        l.locations(),
        [
            ("rust-analyzer", reg),
            ("rust-analyzer", git),
            ("rust-analyzer", tc),
            ("gopls", gomod),
        ]
    );
    let none = libs(&[("HOME", &d.join("nobody"))]);
    assert!(none.locations().is_empty(), "missing locations are none");
}

/// `CARGO_HOME`, `RUSTUP_HOME`, `GOMODCACHE` and `GOROOT` override the defaults; `GOPATH`'s first entry
/// gives the module cache when `GOMODCACHE` is unset; a relative or empty value is no location / unset.
#[test]
fn variables_override_the_defaults() {
    let d = crate::TestDir::new("lsp-libs-vars");
    let cargo = d.join("cargo");
    let reg = mkdir(&cargo.join("registry"));
    let rustup = d.join("rustup");
    let tc = mkdir(&rustup.join("toolchains"));
    let goroot = mkdir(&d.join("goroot"));
    let cache = mkdir(&d.join("modcache"));
    mkdir(&d.join("home/.cargo/registry"));
    let l = libs(&[
        ("HOME", &d.join("home")),
        ("CARGO_HOME", &cargo),
        ("RUSTUP_HOME", &rustup),
        ("GOMODCACHE", &cache),
        ("GOROOT", &goroot),
    ]);
    assert_eq!(
        l.locations(),
        [
            ("rust-analyzer", reg),
            ("rust-analyzer", tc),
            ("gopls", cache),
            ("gopls", goroot),
        ]
    );

    let first = mkdir(&d.join("gp1/pkg/mod"));
    mkdir(&d.join("gp2/pkg/mod"));
    let list = std::env::join_paths([d.join("gp1"), d.join("gp2")]).unwrap();
    let l = libs(&[("GOPATH", Path::new(&list))]);
    assert_eq!(l.locations(), [("gopls", first)]);

    let l = libs(&[
        ("HOME", &d.join("home")),
        ("CARGO_HOME", Path::new("rel/cargo")),
        ("GOROOT", Path::new("")),
    ]);
    assert!(l.locations().is_empty(), "{:?}", l.locations());

    // `.` resolves from the test's own directory, and is still no location: a relative value is never
    // read against ruse's working directory.
    assert!(std::fs::canonicalize(".").is_ok());
    let l = libs(&[("GOROOT", Path::new(".")), ("GOMODCACHE", Path::new("."))]);
    assert!(l.locations().is_empty(), "{:?}", l.locations());
}

/// The real environment gives only absolute, canonical locations (whatever they are on this machine;
/// nothing else is asserted about them).
#[test]
fn the_environment_gives_canonical_locations() {
    for (_, loc) in Libraries::from_env().locations() {
        assert!(loc.is_absolute(), "{loc:?}");
        assert_eq!(std::fs::canonicalize(loc).ok().as_ref(), Some(loc));
    }
}

/// A file matches only its own kind's locations, by canonical prefix: `..` out of a location and a
/// symbolic link from inside one to an untrusted directory match nothing; a file through a symlinked
/// location is placed by its target.
#[cfg(unix)]
#[test]
fn a_file_matches_by_canonical_prefix_only() {
    let d = crate::TestDir::new("lsp-libs-match");
    let home = d.join("home");
    let reg = home.join(".cargo/registry");
    let lib = touch(&reg.join("src/serde-1.0/src/lib.rs"));
    let untrusted = d.join("untrusted");
    let evil = touch(&untrusted.join("evil.rs"));
    let gomod = mkdir(&d.join("gomod"));
    let l = libs(&[("HOME", &home), ("GOMODCACHE", &gomod)]);
    assert!(l.locations().iter().any(|(k, _)| *k == "gopls"));
    assert!(l.holds("rust-analyzer", &lib));
    assert!(!l.holds("gopls", &lib), "another kind's location");
    let go_in_crate = touch(&reg.join("src/serde-1.0/x.go"));
    assert!(!l.holds("gopls", &go_in_crate), "a .go file in a crate");
    let rs_in_mod = touch(&gomod.join("m@v1/build.rs"));
    assert!(
        !l.holds("rust-analyzer", &rs_in_mod),
        "a .rs file in a module"
    );
    assert!(l.holds("gopls", &rs_in_mod), "gopls's location holds it");
    assert!(!l.holds("rust-analyzer", &evil));
    let p = l.protected(std::iter::empty());
    assert!(p.holds(&lib) && p.holds(&rs_in_mod));
    assert!(
        p.holds(&reg.join("src/serde-1.0/new.rs")),
        "a new file, by its parent"
    );
    assert!(!p.holds(&evil));

    let dotdot = reg.join("src/../../../../untrusted/evil.rs");
    assert!(dotdot.exists());
    assert!(!l.holds("rust-analyzer", &dotdot), "`..` out of a location");

    std::os::unix::fs::symlink(&untrusted, reg.join("src/linked")).unwrap();
    let through = reg.join("src/linked/evil.rs");
    assert!(through.exists());
    assert!(!l.holds("rust-analyzer", &through), "a link to outside");
    assert!(!p.holds(&through));
    std::os::unix::fs::symlink(&evil, reg.join("src/evil.rs")).unwrap();
    assert!(!l.holds("rust-analyzer", &reg.join("src/evil.rs")));
    std::os::unix::fs::symlink(d.join("nowhere.rs"), reg.join("src/dangling.rs")).unwrap();
    assert!(!l.holds("rust-analyzer", &reg.join("src/dangling.rs")));

    // A symlinked location is its target: the files really there match, by either path.
    let real = d.join("real-cache");
    let gofile = touch(&real.join("mod@v1/x.go"));
    std::os::unix::fs::symlink(&real, d.join("cache-link")).unwrap();
    let l = libs(&[("GOMODCACHE", &d.join("cache-link"))]);
    assert!(l.holds("gopls", &gofile));
    assert!(l.holds("gopls", &d.join("cache-link/mod@v1/x.go")));
}

/// A location holding the working directory (or equal to it) is dropped: the user's project is never a
/// dependency.
#[test]
fn a_location_holding_the_working_directory_is_dropped() {
    let d = crate::TestDir::new("lsp-libs-cwd");
    let goroot = mkdir(&d.join("goroot"));
    let cwd = mkdir(&goroot.join("src"));
    let cache = mkdir(&d.join("modcache"));
    let l = libs(&[("GOROOT", &goroot), ("GOMODCACHE", &cache)]).without_holding(&cwd);
    assert_eq!(l.locations(), [("gopls", cache.clone())]);
    let l = libs(&[("GOMODCACHE", &cache)]).without_holding(&cache);
    assert!(l.locations().is_empty());
}

/// The protected set keeps every location and carves out only the user's projects that lie inside one:
/// with the working directory in one registry crate, every other crate stays protected (while the routing
/// set drops the registry whole); a project outside every location, or one holding a location (a
/// trusted `~`), carves nothing; a relative project is ignored.
#[test]
fn the_protected_set_carves_out_only_the_projects_inside_it() {
    let d = crate::TestDir::new("lsp-libs-protected");
    let home = d.join("home");
    let reg = home.join(".cargo/registry/src/idx");
    let mine = touch(&reg.join("mine-0.1.0/src/lib.rs"));
    let other = touch(&reg.join("serde-1.0.0/src/lib.rs"));
    let elsewhere = touch(&d.join("proj/src/main.rs"));
    let l = libs(&[("HOME", &home)]);
    let cwd = reg.join("mine-0.1.0");
    let p = l.protected([
        cwd.as_path(),
        home.as_path(),
        d.join("proj").as_path(),
        Path::new("rel"),
    ]);
    assert!(
        !p.holds(&mine),
        "the working directory's crate is carved out"
    );
    assert!(p.holds(&other), "every other crate stays protected");
    assert!(
        p.holds(&reg.join("serde-1.0.0/src/new.rs")),
        "a new file, by its parent"
    );
    assert!(!p.holds(&elsewhere));
    assert!(
        l.clone().without_holding(&cwd).locations().is_empty(),
        "the routing set drops the registry whole"
    );
    assert!(!Libraries::none().protected([cwd.as_path()]).holds(&other));
}

/// RFC-0048 R3.4: a file not created yet under a directory not created yet inside a registry crate is
/// protected, placed by its nearest existing ancestor (`holds` answered "not protected" when the parent was
/// missing, which only `file_in_roots`'s own refusal kept latent); `..` under the missing directory fails
/// closed; a directory holding a location is `under`-checked, one inside a location is not.
#[test]
fn a_new_file_under_a_missing_directory_of_a_location_is_protected() {
    let d = crate::TestDir::new("lsp-libs-walk-up");
    let home = d.join("home");
    let reg = home.join(".cargo/registry");
    touch(&reg.join("src/x/src/lib.rs"));
    let p = libs(&[("HOME", &home)]).protected([home.as_path()]);
    assert!(p.holds(&reg.join("src/x/newdir/f.rs")), "the fail-open");
    assert!(
        p.holds(&reg.join("src/x/a/b/c.rs")),
        "several levels missing"
    );
    assert!(
        p.holds(&reg.join("src/x/missing/../../../../../../elsewhere.rs")),
        "`..` under a missing directory fails closed"
    );
    assert!(
        !p.holds(&home.join("proj/new/f.rs")),
        "outside every location"
    );
    let placed = |q: &Path| crate::config::trust::PlacedPath::local(q).unwrap();
    assert!(p.under(&placed(&home.join(".cargo"))), "holds the registry");
    assert!(p.under(&placed(&reg)), "is the registry");
    assert!(
        !p.under(&placed(&reg.join("src/x"))),
        "inside it: `holds` judges"
    );
    assert!(!p.under(&placed(&home.join("proj"))));
}
