# Builds the made-up "tideline" repo used for README screenshots (fictional people, dates relative to now).
import os, subprocess, time, shutil, sys
root = sys.argv[1]
demo = os.path.join(root, "tideline"); bare = os.path.join(root, "tideline-origin.git")
for p in (demo, bare): shutil.rmtree(p, ignore_errors=True)
os.makedirs(demo)
now = int(time.time())
T = [now - 86*3600]
people = {"mira": ("Mira Chen", "mira@example.com"), "jonas": ("Jonas Berg", "jonas@example.com"),
          "ava": ("Ava Patel", "ava@example.com"), "leo": ("Leo Okafor", "leo@example.com")}
def git(*a, who="mira", step=0):
    env = dict(os.environ)
    if step:
        T[0] += step
    n, e = people[who]
    env.update(GIT_AUTHOR_NAME=n, GIT_AUTHOR_EMAIL=e, GIT_COMMITTER_NAME=n, GIT_COMMITTER_EMAIL=e,
               GIT_AUTHOR_DATE=f"{T[0]} +0000", GIT_COMMITTER_DATE=f"{T[0]} +0000", GIT_CONFIG_GLOBAL="/dev/null")
    return subprocess.run(["git", *a], cwd=demo, env=env, check=True, capture_output=True, text=True).stdout
def w(path, text):
    full = os.path.join(demo, path); os.makedirs(os.path.dirname(full) or demo, exist_ok=True)
    open(full, "w").write(text.lstrip("\n"))
def commit(msg, who="mira", hours=3):
    git("add", "-A"); git("commit", "-q", "-m", msg, who=who, step=int(hours*3600))

git("init", "-q", "-b", "main")
w("README.md", "# tideline\n\nTide tables in your terminal.\n")
w("Cargo.toml", '[package]\nname = "tideline"\nversion = "0.1.0"\nedition = "2024"\n\n[dependencies]\nserde = "1"\n')
w("src/main.rs", '''
mod station;

fn main() {
    let station = station::Station::lookup("Brest").expect("unknown station");
    println!("{}", station.name);
}
''')
w("src/station.rs", '''
pub struct Station {
    pub name: String,
    pub lat: f64,
    pub lon: f64,
}

impl Station {
    pub fn lookup(name: &str) -> Option<Station> {
        match name {
            "Brest" => Some(Station { name: name.into(), lat: 48.38, lon: -4.49 }),
            _ => None,
        }
    }
}
''')
commit("Initial commit", hours=1)
w("src/tide.rs", '''
use crate::station::Station;

/// One high or low water.
pub struct Extreme {
    pub hour: f32,
    pub height: f32,
}

pub fn today(station: &Station) -> Vec<Extreme> {
    let base = (station.lon / 15.0) as f32;
    (0..4).map(|i| Extreme { hour: (base + i as f32 * 6.2).rem_euclid(24.0), height: 4.0 }).collect()
}
''')
w("src/main.rs", '''
mod station;
mod tide;

fn main() {
    let station = station::Station::lookup("Brest").expect("unknown station");
    for e in tide::today(&station) {
        println!("{:>5.1}h  {:.1} m", e.hour, e.height);
    }
}
''')
commit("Add tide predictions for today", hours=5)
git("tag", "v0.1.0")
commit_files = []
w("src/format.rs", '''
use crate::tide::Extreme;

pub fn row(e: &Extreme) -> String {
    let h = e.hour as u32;
    let m = ((e.hour - h as f32) * 60.0) as u32;
    format!("{h:02}:{m:02}  {:.1} m", e.height)
}
''')
w("src/main.rs", '''
mod format;
mod station;
mod tide;

fn main() {
    let station = station::Station::lookup("Brest").expect("unknown station");
    for e in tide::today(&station) {
        println!("{}", format::row(&e));
    }
}
''')
commit("Print times as HH:MM", who="jonas", hours=20)
git("checkout", "-q", "-b", "develop")
w("src/station.rs", '''
pub struct Station {
    pub name: String,
    pub lat: f64,
    pub lon: f64,
}

const KNOWN: &[(&str, f64, f64)] = &[
    ("Brest", 48.38, -4.49),
    ("Dover", 51.11, 1.32),
    ("Lisbon", 38.71, -9.14),
];

impl Station {
    pub fn lookup(name: &str) -> Option<Station> {
        KNOWN
            .iter()
            .find(|(n, ..)| n.eq_ignore_ascii_case(name))
            .map(|&(n, lat, lon)| Station { name: n.into(), lat, lon })
    }
}
''')
commit("Look up stations case-insensitively", who="ava", hours=4)
git("checkout", "-q", "-b", "feature/offline-cache")
w("src/cache.rs", '''
use std::path::PathBuf;

/// Where predictions are kept between runs.
pub fn dir() -> PathBuf {
    std::env::temp_dir().join("tideline")
}

pub fn load(station: &str) -> Option<String> {
    std::fs::read_to_string(dir().join(station)).ok()
}
''')
commit("Cache predictions on disk", who="leo", hours=6)
w("src/cache.rs", '''
use std::path::PathBuf;

/// Where predictions are kept between runs.
pub fn dir() -> PathBuf {
    std::env::temp_dir().join("tideline")
}

pub fn load(station: &str) -> Option<String> {
    std::fs::read_to_string(dir().join(station)).ok()
}

pub fn store(station: &str, text: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir())?;
    std::fs::write(dir().join(station), text)
}
''')
commit("Write the cache after a fresh download", who="leo", hours=2)
git("checkout", "-q", "develop")
w("src/format.rs", '''
use crate::tide::Extreme;

pub fn row(e: &Extreme) -> String {
    let h = e.hour as u32;
    let m = ((e.hour - h as f32) * 60.0).round() as u32 % 60;
    let arrow = if e.height > 3.0 { "▲" } else { "▼" };
    format!("{arrow} {h:02}:{m:02}  {:.1} m", e.height)
}
''')
commit("Mark high and low water with arrows", who="jonas", hours=3)
git("checkout", "-q", "main")
w("README.md", "# tideline\n\nTide tables in your terminal.\n\n```sh\ntideline Brest\n```\n")
commit("README: usage", who="mira", hours=2)
git("checkout", "-q", "develop")
git("merge", "-q", "--no-ff", "feature/offline-cache", "-m", "Merge branch 'feature/offline-cache' into develop", who="ava", step=3*3600)
w("src/main.rs", '''
mod cache;
mod format;
mod station;
mod tide;

fn main() {
    let name = std::env::args().nth(1).unwrap_or_else(|| "Brest".into());
    let Some(station) = station::Station::lookup(&name) else {
        eprintln!("unknown station: {name}");
        std::process::exit(2);
    };
    for e in tide::today(&station) {
        println!("{}", format::row(&e));
    }
}
''')
commit("Take the station from the command line", who="ava", hours=5)
git("checkout", "-q", "main")
git("merge", "-q", "--no-ff", "develop", "-m", "Merge branch 'develop'", who="mira", step=4*3600)
w("Cargo.toml", '[package]\nname = "tideline"\nversion = "0.2.0"\nedition = "2024"\n\n[dependencies]\nserde = "1"\n')
commit("tideline 0.2.0", who="mira", hours=1)
git("tag", "v0.2.0")
git("checkout", "-q", "-b", "fix/timezone")
w("src/tide.rs", '''
use crate::station::Station;

/// One high or low water.
pub struct Extreme {
    pub hour: f32,
    pub height: f32,
}

/// Hours between local time and UTC, from the station's longitude.
fn utc_offset(station: &Station) -> f32 {
    (station.lon / 15.0).round() as f32
}

pub fn today(station: &Station) -> Vec<Extreme> {
    let base = utc_offset(station);
    (0..4)
        .map(|i| Extreme { hour: (base + i as f32 * 6.2).rem_euclid(24.0), height: if i % 2 == 0 { 5.1 } else { 1.3 } })
        .collect()
}
''')
commit("Round the UTC offset to whole hours", who="jonas", hours=6)
git("checkout", "-q", "develop")
w("src/station.rs", open(os.path.join(demo,"src/station.rs")).read().replace('    ("Lisbon", 38.71, -9.14),\n', '    ("Lisbon", 38.71, -9.14),\n    ("Reykjavik", 64.15, -21.94),\n    ("Sydney", -33.86, 151.21),\n'))
commit("Add Reykjavik and Sydney", who="ava", hours=4)
git("checkout", "-q", "-b", "feature/week-view")
w("src/week.rs", '''
use crate::station::Station;
use crate::tide::{self, Extreme};

/// Seven days of high and low water.
pub fn week(station: &Station) -> Vec<Vec<Extreme>> {
    (0..7).map(|_| tide::today(station)).collect()
}
''')
commit("Week view: seven days of tides", who="leo", hours=5)
git("checkout", "-q", "main")
git("merge", "-q", "--no-ff", "fix/timezone", "-m", "Merge branch 'fix/timezone'", who="mira", step=3*3600)
git("checkout", "-q", "develop")
git("merge", "-q", "main", "-m", "Merge branch 'main' into develop", who="ava", step=2*3600)
w("src/format.rs", open(os.path.join(demo,"src/format.rs")).read().replace('    let arrow = if e.height > 3.0 { "▲" } else { "▼" };', '    let arrow = if e.height > 3.0 { "▲ high" } else { "▼ low " };'))
commit("Spell out high / low next to the arrow", who="jonas", hours=3)
# remote
subprocess.run(["git", "clone", "-q", "--bare", demo, bare], check=True)
git("remote", "add", "origin", bare); git("fetch", "-q", "origin")
# a second remote (the sidebar marks the one P pushes to)
up = os.path.join(root, "tideline-upstream.git")
shutil.rmtree(up, ignore_errors=True)
subprocess.run(["git", "clone", "-q", "--bare", bare, up], check=True)
git("remote", "add", "upstream", up); git("fetch", "-q", "upstream")
for b in ("main", "develop"):
    git("branch", "-q", "--set-upstream-to", f"origin/{b}", b)
git("checkout", "-q", "develop")
w("src/week.rs", "")
os.remove(os.path.join(demo, "src/week.rs"))
# local, unpushed work on develop
w("src/format.rs", open(os.path.join(demo,"src/format.rs")).read().replace('format!("{arrow} {h:02}:{m:02}  {:.1} m", e.height)', 'format!("{arrow}  {h:02}:{m:02}  {:>4.1} m", e.height)'))
# two unrelated changes in one commit: the README shows it being split
w("README.md", open(os.path.join(demo,"README.md")).read() + "\n```\n▲ high  05:12   5.1 m\n▼ low   11:24   1.3 m\n```\n")
commit("Align the height column, show sample output", who="mira", hours=1)
T[0] = now - 50*60
w("src/cache.rs", open(os.path.join(demo,"src/cache.rs")).read() + "\npub fn clear() -> std::io::Result<()> {\n    std::fs::remove_dir_all(dir())\n}\n")
git("stash", "push", "-q", "-m", "WIP: cache clear command")
# working tree changes
w("src/station.rs", open(os.path.join(demo,"src/station.rs")).read().replace('    ("Sydney", -33.86, 151.21),\n', '    ("Sydney", -33.86, 151.21),\n    ("Cape Town", -33.92, 18.42),\n    ("Halifax", 44.65, -63.57),\n').replace("pub struct Station {", "#[derive(Debug, Clone)]\npub struct Station {"))
w("src/main.rs", open(os.path.join(demo,"src/main.rs")).read().replace('        eprintln!("unknown station: {name}");', '        eprintln!("unknown station: {name} (try: tideline --list)");'))
w("docs/stations.md", "# Stations\n\n| Name | Lat | Lon |\n|---|---|---|\n| Brest | 48.38 | -4.49 |\n")
git("add", "src/main.rs")
