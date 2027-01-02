//! Operations of a toy that read and write files at the paths of their callers.
#![cfg(test)]
#![cfg(feature = "testkit")]

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Barrier, LazyLock};
use std::thread;

use dodai::database::{Database, Schema};
use dodai::files::Files;
use dodai::op::{Idempotency, Op, OpKind, Operation, Paths, Registry};
use dodai::testkit::TestHome;
use dodai::{CallMeta, Engine, Error, Result, Tx, idempotency};
use rusqlite::TransactionBehavior;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tempfile::TempDir;

const MAX_BYTES: u64 = 100;
const SCHEMA: Schema = Schema {
    product: "Folder",
    foreign_reason: "not_a_folder_store",
    application_id: 0x464f_4c44,
    migrations: &[
        "PRAGMA application_id = 0x464f4c44;
         CREATE TABLE papers (name TEXT PRIMARY KEY, text TEXT NOT NULL) STRICT;",
        idempotency::TABLE,
    ],
};

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct KeepInput {
    path: String,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct Paper {
    name: String,
    text: String,
}

/// Keeps the text of a file under its name.
struct PaperKeep;

impl Op<Files> for PaperKeep {
    const NAME: &'static str = "paper_keep";
    const DESCRIPTION: &'static str = "Keeps a paper.";
    const KIND: OpKind = OpKind::Write {
        idempotency: Idempotency::Optional,
    };
    const PATHS: Paths = Paths::Reads;
    type Input = KeepInput;
    type Output = Paper;
    type Prepared = String;

    fn prepare(files: &Files, input: &KeepInput) -> Result<String> {
        let file = files.open_source("path", &input.path, |field, bytes| {
            if bytes > MAX_BYTES {
                return Err(Error::invalid_input(field, "the file is too large"));
            }
            Ok(())
        })?;
        let mut text = String::new();
        file.take(MAX_BYTES)
            .read_to_string(&mut text)
            .map_err(|error| Error::io(format!("cannot read the file: {error}")))?;
        Ok(text)
    }

    fn run(tx: &Tx<'_, Files>, input: &KeepInput, text: String) -> Result<Paper> {
        let name = input.path.rsplit(['/', '\\']).next().unwrap_or_default();
        tx.conn().execute(
            "INSERT OR REPLACE INTO papers (name, text) VALUES (?1, ?2)",
            [name, &text],
        )?;
        let name = name.to_owned();
        Ok(Paper { name, text })
    }
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct CopyInput {
    name: String,
    dest: String,
    #[serde(default)]
    overwrite: bool,
}

#[derive(Serialize, Deserialize, JsonSchema)]
struct Copied {
    path: String,
}

/// Writes a paper to a file.
struct PaperCopy;

impl Op<Files> for PaperCopy {
    const NAME: &'static str = "paper_copy";
    const DESCRIPTION: &'static str = "Copies a paper.";
    const KIND: OpKind = OpKind::Read;
    const PATHS: Paths = Paths::Writes;
    type Input = CopyInput;
    type Output = Copied;
    type Prepared = ();

    fn run(tx: &Tx<'_, Files>, input: &CopyInput, (): ()) -> Result<Copied> {
        let text: String = tx.conn().query_row(
            "SELECT text FROM papers WHERE name = ?1",
            [&input.name],
            |row| row.get(0),
        )?;
        let files = tx.env();
        let write = |file: &mut File| {
            file.write_all(text.as_bytes())
                .map_err(|error| files.write_failed("dest", &error))?;
            if text == "fails" {
                return Err(files.write_failed("dest", &std::io::ErrorKind::StorageFull.into()));
            }
            Ok(())
        };
        let path = files.write_dest("dest", &input.dest, &input.name, input.overwrite, write)?;
        Ok(Copied {
            path: path.display().to_string(),
        })
    }
}

fn registry() -> &'static Registry<Files> {
    static REGISTRY: LazyLock<Registry<Files>> = LazyLock::new(|| {
        Registry::new(vec![
            Operation::of::<PaperKeep>(),
            Operation::of::<PaperCopy>(),
        ])
    });
    &REGISTRY
}

fn open(home: &TestHome) -> Engine<Files> {
    let files = Files {
        home: home.home().clone(),
        database: "folder.db",
        temporary: ".folder-",
        stand_in: None,
    };
    let database = Database::open(&home.path().join(files.database), &SCHEMA).unwrap();
    Engine::new(database, files, registry())
}

/// A store, and a directory for the files of the caller.
struct Setup {
    // Before `home`: an open database cannot be deleted on Windows.
    engine: Engine<Files>,
    home: TestHome,
    dir: TempDir,
}

/// Paths that no call may judge when it has a stand-in: one of each system, a relative one and a
/// share.
const FOREIGN: [&str; 4] = [
    r"C:\none\a.txt",
    "/none/a.txt",
    "a.txt",
    r"\\host.invalid\share\a.txt",
];

impl Setup {
    fn new() -> Self {
        let home = TestHome::new();
        Self {
            engine: open(&home),
            home,
            dir: TempDir::new().unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn file(&self, name: &str, content: &str) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, content).unwrap();
        path
    }

    /// Keeps a paper without a file.
    fn paper(&self, name: &str, text: &str) {
        let scope = self.engine.begin(TransactionBehavior::Immediate, "");
        let scope = scope.unwrap();
        let insert = "INSERT OR REPLACE INTO papers (name, text) VALUES (?1, ?2)";
        scope.tx().conn().execute(insert, [name, text]).unwrap();
        scope.commit().unwrap();
    }

    fn keep(&self, path: &str) -> Result<Value> {
        let input = json!({"path": path});
        self.engine.call("paper_keep", input, &CallMeta::default())
    }

    fn copy(&self, dest: &str, overwrite: bool) -> Result<String> {
        let input = json!({"name": "a.txt", "dest": dest, "overwrite": overwrite});
        let output = self
            .engine
            .call("paper_copy", input, &CallMeta::default())?;
        Ok(output["path"].as_str().unwrap().to_owned())
    }

    /// A call with a stand-in.
    fn with(&self, stand_in: &Path, op: &str, input: Value, key: Option<&str>) -> Result<Value> {
        let files = Files {
            stand_in: Some(stand_in.to_owned()),
            ..self.engine.env().clone()
        };
        let meta = CallMeta {
            idempotency_key: key.map(str::to_owned),
            ..CallMeta::default()
        };
        self.engine.call_in(&files, op, input, &meta)
    }

    /// The names in the directory of the caller.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// Asserts the code of an error, and that it names the field and nothing of these paths.
#[track_caller]
fn refused<T: std::fmt::Debug>(
    result: Result<T>,
    code: &str,
    field: &str,
    paths: &[&Path],
) -> Error {
    let error = result.unwrap_err();
    assert_eq!(error.code().as_str(), code, "{error}");
    if code == "invalid_input" {
        assert_eq!(error.details()["field"], field, "{error}");
    } else {
        assert!(error.message().contains(&format!("`{field}`")), "{error}");
    }
    assert!(error.hint().is_some(), "{error}");
    // JSON doubles the separators of Windows.
    let said = json!(error).to_string().replace(r"\\", r"\");
    for path in paths {
        assert!(!said.contains(text(path)), "{said}");
        let name = path.file_name().unwrap_or_default().to_str().unwrap();
        assert!(name.is_empty() || !said.contains(name), "{said}");
    }
    error
}

#[test]
fn a_file_is_read_and_written_at_the_path_of_the_caller() {
    let setup = Setup::new();
    let kept = setup.keep(text(&setup.file("a.txt", "dear"))).unwrap();
    assert_eq!(kept, json!({"name": "a.txt", "text": "dear"}));
    let copy = setup.path("copy.txt");
    assert_eq!(setup.copy(text(&copy), false).unwrap(), text(&copy));
    assert_eq!(fs::read_to_string(&copy).unwrap(), "dear");

    // A directory gets the file under its own name, also with a separator at the end.
    let folder = setup.path("folder");
    fs::create_dir(&folder).unwrap();
    let inner = folder.join("a.txt");
    assert_eq!(setup.copy(text(&folder), false).unwrap(), text(&inner));
    let slash = format!("{}/", text(&folder));
    assert_eq!(setup.copy(&slash, true).unwrap(), text(&inner));
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    assert_eq!(setup.names(), ["a.txt", "copy.txt", "folder"]);
}

#[test]
fn a_path_has_to_be_absolute() {
    let setup = Setup::new();
    setup.paper("a.txt", "x");
    for path in ["", "sent.txt", "./sent.txt", "../sent.txt"] {
        let sent = [Path::new(path)];
        refused(
            setup.keep(path),
            "invalid_input",
            "path",
            if path.is_empty() { &[] } else { &sent },
        );
        refused(
            setup.copy(path, true),
            "invalid_input",
            "dest",
            if path.is_empty() { &[] } else { &sent },
        );
    }
}

#[test]
fn a_source_has_to_be_a_file_within_the_limit() {
    let setup = Setup::new();
    for path in [
        setup.path("missing.txt"),
        setup.dir.path().to_owned(),
        #[cfg(unix)]
        PathBuf::from("/dev/null"),
    ] {
        refused(setup.keep(text(&path)), "io", "path", &[&path]);
    }
    // Said before it is opened, which a pipe would wait for.
    let error = setup.keep(text(setup.dir.path())).unwrap_err();
    assert_eq!(error.message(), "`path` is not a file");
    let exact = setup.file("exact", &"x".repeat(MAX_BYTES as usize));
    setup.keep(text(&exact)).unwrap();
    let large = setup.file("large", &"x".repeat(MAX_BYTES as usize + 1));
    let error = setup.keep(text(&large)).unwrap_err();
    assert_eq!(error.details()["field"], "path");
}

#[test]
fn the_database_is_not_a_source() {
    let setup = Setup::new();
    setup.paper("a.txt", "x");
    let database = setup.home.path().join("folder.db");
    let beside = |suffix: &str| PathBuf::from(format!("{}{suffix}", text(&database)));
    let files = [database.clone(), beside("-wal"), beside("-shm")];
    let mut paths = files.to_vec();
    // Another way to write the same path.
    fs::create_dir(setup.home.path().join("sub")).unwrap();
    paths.push(setup.home.path().join("sub").join("..").join("folder.db"));
    #[cfg(windows)]
    paths.push(PathBuf::from(text(&database).to_uppercase()));
    let mut hard_links = Vec::new();
    for (index, file) in files.iter().enumerate() {
        let hard = setup.path(&format!("hard{index}"));
        fs::hard_link(file, &hard).unwrap();
        hard_links.push(hard);
        #[cfg(unix)]
        {
            let soft = setup.path(&format!("soft{index}"));
            std::os::unix::fs::symlink(file, &soft).unwrap();
            paths.push(soft);
        }
    }
    paths.extend(hard_links.clone());
    for path in paths {
        assert!(path.exists(), "{path:?}");
        refused(setup.keep(text(&path)), "invalid_input", "path", &[&path]);
        // A stand-in is no way around it either.
        let input = json!({"path": "a.txt"});
        let result = setup.with(&path, "paper_keep", input, None);
        refused(result, "invalid_input", "path", &[&path]);
    }
    // Only the files of this store, and not by their name.
    setup.keep(text(&setup.file("folder.db", "mine"))).unwrap();

    // Looking at the files disturbs neither a write that holds them nor what comes after it.
    let scope = setup.engine.begin(TransactionBehavior::Immediate, "");
    let scope = scope.unwrap();
    let insert = "INSERT INTO papers (name, text) VALUES ('b.txt', 'later')";
    scope.tx().conn().execute(insert, []).unwrap();
    // The engine is busy with the scope, so the files are asked directly.
    let files = setup.engine.env();
    for hard in &hard_links {
        let read = files.open_source("path", text(hard), |_, _| Ok(()));
        refused(read, "invalid_input", "path", &[hard]);
        let write = files.write_dest("dest", text(hard), "f", true, |_| panic!("called"));
        refused(write, "invalid_input", "dest", &[hard]);
    }
    scope.commit().unwrap();
    let dest = setup.path("after.txt");
    let input = json!({"name": "b.txt", "dest": text(&dest)});
    let other = open(&setup.home);
    other
        .call("paper_copy", input, &CallMeta::default())
        .unwrap();
    assert_eq!(fs::read_to_string(dest).unwrap(), "later");
}

#[test]
fn an_existing_file_is_replaced_only_on_request() {
    let setup = Setup::new();
    setup.paper("a.txt", "new");
    let dest = setup.file("mine.txt", "old, and longer");
    let error = refused(setup.copy(text(&dest), false), "conflict", "dest", &[&dest]);
    assert_eq!(error.details()["reason"], "file_exists");
    assert!(error.hint().unwrap().contains("overwrite: true"));
    assert_eq!(fs::read_to_string(&dest).unwrap(), "old, and longer");
    setup.copy(text(&dest), true).unwrap();
    assert_eq!(fs::read_to_string(&dest).unwrap(), "new");
    // The file of a directory is not named either, because its name was stored.
    let stored = setup.file("a.txt", "old");
    let dir = setup.dir.path();
    refused(setup.copy(text(dir), false), "conflict", "dest", &[&stored]);
    assert_eq!(setup.names(), ["a.txt", "mine.txt"]);
}

#[test]
fn a_directory_is_neither_created_nor_replaced() {
    let setup = Setup::new();
    setup.paper("a.txt", "x");
    let below_a_file = setup.file("file", "x").join("b.txt");
    let missing = setup.path("missing");
    let slash = PathBuf::from(format!("{}/", text(&missing)));
    for dest in [missing.join("b.txt"), slash, below_a_file] {
        let error = refused(setup.copy(text(&dest), true), "io", "dest", &[&dest]);
        assert!(error.hint().unwrap().contains("Create the directory"));
    }
    let folder = setup.path("folder");
    fs::create_dir_all(folder.join("a.txt")).unwrap();
    for overwrite in [false, true] {
        refused(
            setup.copy(text(&folder), overwrite),
            "io",
            "dest",
            &[&folder],
        );
    }
    assert!(folder.join("a.txt").is_dir());
    assert_eq!(setup.names(), ["file", "folder"]);
}

/// A second path to a directory.
fn link_directory(link: &Path, directory: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(directory, link).unwrap();
    // Unlike a symbolic link, a junction needs no rights.
    #[cfg(windows)]
    {
        let mut command = std::process::Command::new("cmd");
        let made = command.args(["/C", "mklink", "/J"]).args([link, directory]);
        assert!(made.output().unwrap().status.success());
    }
}

#[test]
fn nothing_is_written_into_the_home() {
    let setup = Setup::new();
    setup.paper("a.txt", "x");
    let home = setup.home.path();
    fs::create_dir(home.join("sub")).unwrap();
    let link = setup.path("link");
    link_directory(&link, home);
    let before = fs::read_dir(home).unwrap().count();
    for dest in [
        home.to_owned(),
        home.join("new.txt"),
        home.join("folder.db"),
        home.join("sub"),
        home.join("sub").join("new.txt"),
        // Nobody is told to create a directory there.
        home.join("missing").join("new.txt"),
        home.join("missing/"),
        home.join("folder.db").join("new.txt"),
        link.clone(),
        link.join("new.txt"),
        link.join("sub").join("new.txt"),
    ] {
        for overwrite in [false, true] {
            let result = setup.copy(text(&dest), overwrite);
            refused(result, "invalid_input", "dest", &[&dest]);
        }
    }
    assert_eq!(fs::read_dir(home).unwrap().count(), before);
    assert_eq!(fs::read_dir(home.join("sub")).unwrap().count(), 0);
}

#[test]
fn a_directory_that_the_home_links_to_is_protected() {
    let setup = Setup::new();
    setup.paper("a.txt", "x");
    let outside = setup.path("linked");
    fs::create_dir(&outside).unwrap();
    link_directory(&setup.home.path().join("link"), &outside);
    for dest in [&outside, &outside.join("new.txt")] {
        let result = setup.copy(text(dest), false);
        refused(result, "invalid_input", "dest", &[dest]);
    }
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
fn a_file_that_appears_during_the_write_is_kept() {
    let setup = Setup::new();
    let dest = setup.path("b.txt");
    // Also an empty one.
    for theirs in ["", "theirs"] {
        let files = setup.engine.env();
        let result = files.write_dest("dest", text(&dest), "a.txt", false, |file| {
            fs::write(&dest, theirs).unwrap();
            file.write_all(b"ours").unwrap();
            Ok(())
        });
        refused(result, "conflict", "dest", &[&dest]);
        assert_eq!(fs::read_to_string(&dest).unwrap(), theirs);
        assert_eq!(setup.names(), ["b.txt"]);
        fs::remove_file(&dest).unwrap();
    }
}

#[test]
fn a_failed_write_leaves_nothing() {
    let setup = Setup::new();
    setup.paper("a.txt", "fails");
    let old = setup.file("old.txt", "old");
    for dest in [&old, &setup.path("new.txt")] {
        let error = refused(setup.copy(text(dest), true), "io", "dest", &[dest]);
        assert!(error.hint().unwrap().contains("this directory"), "{error}");
    }
    assert_eq!(setup.names(), ["old.txt"]);
    assert_eq!(fs::read_to_string(old).unwrap(), "old");
}

#[test]
fn a_name_that_leads_elsewhere_is_not_written() {
    let setup = Setup::new();
    let folder = setup.path("folder");
    fs::create_dir(&folder).unwrap();
    let absolute = setup.path("out.txt");
    for name in [
        "../out.txt",
        "",
        ".",
        "..",
        "sub/out.txt",
        "out.txt/",
        text(&absolute),
    ] {
        for stand_in in [None, Some(setup.path("stand-in"))] {
            let files = Files {
                stand_in,
                ..setup.engine.env().clone()
            };
            let result = files.write_dest("dest", text(&folder), name, true, |_| panic!("called"));
            assert_eq!(result.unwrap_err().code().as_str(), "internal", "{name}");
        }
    }
    assert_eq!(setup.names(), ["folder"]);
}

#[test]
fn one_of_many_writers_gets_the_name() {
    let setup = Setup::new();
    setup.paper("a.txt", "whole");
    let dest = setup.path("b.txt");
    let barrier = Barrier::new(8);
    let results: Vec<_> = thread::scope(|scope| {
        let writers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    let engine = open(&setup.home);
                    let input = json!({"name": "a.txt", "dest": dest});
                    barrier.wait();
                    engine.call("paper_copy", input, &CallMeta::default())
                })
            })
            .collect();
        writers
            .into_iter()
            .map(|writer| writer.join().unwrap())
            .collect()
    });
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    for error in results.into_iter().filter_map(Result::err) {
        assert_eq!(error.details()["reason"], "file_exists", "{error}");
    }
    assert_eq!(fs::read_to_string(&dest).unwrap(), "whole");
    assert_eq!(setup.names(), ["b.txt"]);
}

#[test]
fn a_stand_in_is_read_instead_of_the_path() {
    let setup = Setup::new();
    let missing = setup.path("missing");
    for (number, path) in FOREIGN.into_iter().enumerate() {
        let stand_in = setup.file("stand-in", &format!("text {number}"));
        let keep =
            |stand_in: &Path, key| setup.with(stand_in, "paper_keep", json!({"path": path}), key);
        let result = keep(&missing, Some(path));
        refused(result, "io", "path", &[Path::new(path), &missing]);
        let first = keep(&stand_in, Some(path)).unwrap();
        assert_eq!(first["name"], "a.txt", "{path}");
        assert_eq!(first["text"], format!("text {number}"));
        // The stand-in is no part of the request.
        for other in [&setup.file("other", "other"), &missing] {
            let again = keep(other, Some(path)).unwrap();
            assert_eq!(again["replayed"], true);
            assert_eq!(again["text"], first["text"]);
        }
        // The limit holds for it.
        let large = setup.file("large", &"x".repeat(MAX_BYTES as usize + 1));
        let error = keep(&large, None).unwrap_err();
        assert_eq!(error.details()["field"], "path");
    }
}

#[test]
fn a_stand_in_is_written_instead_of_the_destination() {
    let setup = Setup::new();
    setup.paper("a.txt", "x");
    let in_home = setup.home.path().join("x");
    let mine = setup.file("mine", "mine");
    let copy = |stand_in: &Path, dest: &str| {
        setup.with(
            stand_in,
            "paper_copy",
            json!({"name": "a.txt", "dest": dest}),
            None,
        )
    };
    for dest in FOREIGN.into_iter().chain([text(&in_home), text(&mine)]) {
        for stand_in in [setup.path("new"), setup.file("there", "longer than it")] {
            assert_eq!(copy(&stand_in, dest).unwrap()["path"], "a.txt", "{dest}");
            assert_eq!(fs::read_to_string(&stand_in).unwrap(), "x");
            fs::remove_file(stand_in).unwrap();
        }
    }
    // A server keeps them in the home.
    copy(&in_home, FOREIGN[0]).unwrap();
    assert_eq!(fs::read_to_string(&in_home).unwrap(), "x");

    setup.paper("a.txt", "fails");
    let stand_in = setup.path("stand-in");
    let below_nothing = setup.path("none").join("stand-in");
    for stand_in in [&stand_in, &below_nothing] {
        let paths = [Path::new(FOREIGN[0]), stand_in.as_path()];
        let error = refused(copy(stand_in, FOREIGN[0]), "io", "dest", &paths);
        assert!(error.hint().unwrap().contains("disk of the store"));
    }
    assert_eq!(setup.names(), ["mine"]);
    assert_eq!(fs::read_to_string(&mine).unwrap(), "mine");
}

#[test]
fn a_write_does_not_follow_a_link_at_the_stand_in() {
    let setup = Setup::new();
    setup.paper("a.txt", "x");
    let theirs = setup.file("theirs", "theirs");
    let stand_in = setup.path("stand-in");
    let links: &[fn(&Path, &Path)] = &[
        |target, link| fs::hard_link(target, link).unwrap(),
        #[cfg(unix)]
        |target, link| std::os::unix::fs::symlink(target, link).unwrap(),
    ];
    for link in links {
        link(&theirs, &stand_in);
        let input = json!({"name": "a.txt", "dest": "a.txt"});
        setup.with(&stand_in, "paper_copy", input, None).unwrap();
        assert_eq!(fs::read_to_string(&theirs).unwrap(), "theirs");
        assert!(fs::symlink_metadata(&stand_in).unwrap().is_file());
        assert_eq!(fs::read_to_string(&stand_in).unwrap(), "x");
        fs::remove_file(&stand_in).unwrap();
    }
}

/// Links to a file; false when this user of Windows may not.
fn link_file(link: &Path, file: &Path) -> bool {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(file, link).is_ok();
    #[cfg(windows)]
    return std::os::windows::fs::symlink_file(file, link).is_ok();
}

#[test]
fn a_database_that_the_home_links_to_is_protected() {
    let home = TestHome::new();
    let data = TempDir::new().unwrap();
    let real = data.path().join("folder.db");
    fs::write(&real, "").unwrap();
    if !link_file(&home.path().join("folder.db"), &real) {
        assert_eq!(std::env::consts::OS, "windows", "a link can be created");
        return;
    }
    let setup = Setup {
        engine: open(&home),
        home,
        dir: TempDir::new().unwrap(),
    };
    setup.paper("a.txt", "x");
    let beside = |suffix: &str| data.path().join(format!("folder.db{suffix}"));
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let path = beside(suffix);
        for overwrite in [false, true] {
            let result = setup.copy(text(&path), overwrite);
            refused(result, "invalid_input", "dest", &[&path]);
        }
        let out = setup
            .engine
            .env()
            .write_out(&path, true, |_| panic!("called"));
        refused(out, "invalid_input", "out", &[&path]);
        if path.exists() {
            refused(setup.keep(text(&path)), "invalid_input", "path", &[&path]);
        }
    }
    assert!(!beside("-journal").exists());
    // Only its files are protected, not what is beside them.
    setup.copy(text(&beside(".txt")), false).unwrap();
    open(&setup.home);
}

#[test]
fn a_panic_during_the_write_leaves_nothing() {
    let setup = Setup::new();
    let old = setup.file("old.txt", "old");
    let stand_in = Files {
        stand_in: Some(setup.path("stand-in")),
        ..setup.engine.env().clone()
    };
    for files in [setup.engine.env(), &stand_in] {
        let write = std::panic::AssertUnwindSafe(|| {
            files.write_dest("dest", text(&old), "a.txt", true, |_| panic!("on purpose"))
        });
        assert!(std::panic::catch_unwind(write).is_err());
        assert_eq!(setup.names(), ["old.txt"]);
    }
    assert_eq!(fs::read_to_string(old).unwrap(), "old");
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;

    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;

    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
#[test]
fn a_written_stand_in_is_a_new_file_that_only_its_user_reads() {
    let setup = Setup::new();
    let path = setup.path("stand-in");
    let files = Files {
        stand_in: Some(path.clone()),
        ..setup.engine.env().clone()
    };
    for before in [None, Some(0o600), Some(0o666)] {
        let mut old = before.map(|mode| {
            setup.file("stand-in", "");
            set_mode(&path, mode);
            File::open(&path).unwrap()
        });
        let write = |file: &mut File| {
            // From the start, not only when it is complete.
            assert_eq!(mode(&path), 0o600);
            file.write_all(b"x").unwrap();
            Ok(())
        };
        files
            .write_dest("dest", "a", "a.txt", false, write)
            .unwrap();
        assert_eq!(mode(&path), 0o600);
        assert_eq!(fs::read_to_string(&path).unwrap(), "x");
        // As documented: a handle from before the call has the file that was removed.
        if let Some(old) = &mut old {
            assert_eq!(old.read(&mut [0]).unwrap(), 0);
        }
        fs::remove_file(&path).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn a_replaced_file_hands_its_mode_on() {
    let setup = Setup::new();
    let dest = setup.file("b.txt", "old");
    for before in [0o600, 0o640, 0o666, 0o400] {
        set_mode(&dest, before);
        let write = |_: &mut File| {
            let names = setup.names();
            let unfinished = names.iter().find(|name| name.starts_with(".folder-"));
            assert_eq!(mode(&setup.path(unfinished.unwrap())), before);
            Ok(())
        };
        let files = setup.engine.env();
        files
            .write_dest("dest", text(&dest), "a.txt", true, write)
            .unwrap();
        assert_eq!(mode(&dest), before);
    }
}

#[cfg(unix)]
#[test]
fn a_private_file_is_private_while_it_is_written() {
    let setup = Setup::new();
    let dest = setup.path("b.txt");
    for before in [None, Some(0o644), Some(0o600)] {
        if let Some(before) = before {
            setup.file("b.txt", "old");
            set_mode(&dest, before);
        }
        let write = |file: &mut File| {
            let names = setup.names();
            let unfinished = names.iter().find(|name| name.starts_with(".folder-"));
            assert_eq!(mode(&setup.path(unfinished.unwrap())), 0o600);
            file.write_all(b"secret").unwrap();
            Ok(())
        };
        let files = setup.engine.env();
        files
            .write_private_dest("dest", text(&dest), "a.txt", before.is_some(), write)
            .unwrap();
        assert_eq!(mode(&dest), 0o600);
        assert_eq!(fs::read_to_string(&dest).unwrap(), "secret");
    }
}

#[test]
fn a_private_file_follows_the_rules_for_a_destination() {
    let setup = Setup::new();
    let dest = setup.file("b.txt", "old");
    let files = setup.engine.env();
    let error = files
        .write_private_dest("dest", text(&dest), "a.txt", false, |_| panic!("called"))
        .unwrap_err();
    assert_eq!(error.details()["reason"], "file_exists");
    assert_eq!(fs::read_to_string(&dest).unwrap(), "old");
}

#[test]
fn the_file_of_the_command_line_gets_the_result_of_the_call() {
    let setup = Setup::new();
    let out = setup.path("out.json");
    let deliver = |force| {
        setup.engine.env().write_out(&out, force, |file| {
            // Judged already, but not there yet.
            let found = setup.names().iter().any(|name| name == "out.json");
            assert_eq!(found, force);
            let source = text(&setup.file("a.txt", "dear")).to_owned();
            let result = setup.keep(&source)?;
            file.write_all(result.to_string().as_bytes())
                .map_err(|error| Error::io(error.to_string()))
        })
    };
    deliver(false).unwrap();
    deliver(true).unwrap();
    let error = setup
        .engine
        .env()
        .write_out(&out, false, |_| panic!("called"));
    refused(error, "conflict", "--out", &[&out]);
    let written = fs::read_to_string(&out).unwrap();
    assert!(written.contains("dear"));
    assert_eq!(setup.names(), ["a.txt", "out.json"]);
}

#[cfg(unix)]
#[test]
fn a_link_is_replaced_itself() {
    let setup = Setup::new();
    setup.paper("a.txt", "x");
    let target = setup.file("target", "theirs");
    let link = setup.path("link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    refused(setup.copy(text(&link), false), "conflict", "dest", &[&link]);
    setup.copy(text(&link), true).unwrap();
    assert!(fs::symlink_metadata(&link).unwrap().is_file());
    assert_eq!(fs::read_to_string(target).unwrap(), "theirs");
}

#[cfg(windows)]
#[test]
fn a_share_or_a_device_is_not_opened() {
    let setup = Setup::new();
    setup.paper("a.txt", "x");
    for path in [
        r"\\host.invalid\share\b.txt",
        r"\\?\UNC\host.invalid\share\b.txt",
        // Every Windows has this pipe. Reading it would wait forever.
        r"\\.\pipe\lsass",
    ] {
        let sent = [Path::new(path)];
        refused(setup.keep(path), "invalid_input", "path", &sent);
        refused(setup.copy(path, true), "invalid_input", "dest", &sent);
    }
}

#[cfg(windows)]
#[test]
fn the_long_form_of_a_drive_is_accepted() {
    let setup = Setup::new();
    let source = setup.file("a.txt", "x").canonicalize().unwrap();
    assert!(text(&source).starts_with(r"\\?\"));
    setup.keep(text(&source)).unwrap();
    let dest = source.with_file_name("b.txt");
    setup.copy(text(&dest), false).unwrap();
    assert_eq!(fs::read(setup.path("b.txt")).unwrap(), b"x");
}

#[cfg(windows)]
#[test]
fn a_name_that_windows_changes_creates_nothing() {
    let setup = Setup::new();
    setup.paper("a.txt", "new");
    setup.file("a.txt", "x");
    let folder = setup.path("folder");
    fs::create_dir(&folder).unwrap();
    for name in [
        "b.txt:stream",
        "a.txt:x",
        "b.txt::$DATA",
        "b.txt.",
        "b.txt ",
        "a.txt . ",
    ] {
        let dest = setup.path(name);
        refused(
            setup.copy(text(&dest), true),
            "invalid_input",
            "dest",
            &[&dest],
        );
    }
    let spaced = PathBuf::from(format!("{} ", text(&folder)));
    for dest in [spaced.clone(), spaced.join("b.txt")] {
        assert!(setup.copy(text(&dest), true).is_err());
    }
    assert_eq!(setup.names(), ["a.txt", "folder"]);
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
    assert_eq!(fs::read_to_string(setup.path("a.txt")).unwrap(), "x");
}
