//! Files that an operation reads or writes at a path its caller gives.
//!
//! No error names a path or a file name, because both are sent or stored text. They name the field.

use std::fs::{self, File, Metadata};
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf, Prefix};
use std::thread;
use std::time::Duration;

use uuid::Uuid;

use crate::error::{Error, Result};
use crate::home::Home;

const ACCESS_ATTEMPTS: u64 = 10;
const CHECK_SOURCE: &str = "Check that the path names an existing file that you may read.";
const CHECK_STORE_DISK: &str =
    "Check that the disk of the store works and has free space, then send the same call again.";
const NO_DIRECTORY: &str = "Create the directory first, or choose an existing one.";
const CHECK_DEST: &str = "Check that you may write to this directory, that its disk has free space and that no program has the file open.";

/// The files at the paths of callers, for the `Env` of a product with operations that take one.
///
/// A path has to be absolute and on a local disk, and the home is protected: nothing is written
/// into it, and its database is not read. A home that does not exist protects only its place. When
/// it cannot be told where the home or its database is, every path is refused.
#[derive(Debug, Clone)]
pub struct Files {
    /// The home of the store.
    pub home: Home,
    /// The file name of the database in the home, such as `example.db`.
    pub database: &'static str,
    /// The start of the names of unfinished files beside a destination, such as `.example-`.
    pub temporary: &'static str,
    /// The file that `open_source` and `write_dest` use instead of the path of the input, which is
    /// then neither opened nor judged. For a server, whose callers name files of their own
    /// machines: give it to one call with `Engine::call_in`.
    ///
    /// It is trusted. Only a server sets it, to a file of its own, never to a path that came with a
    /// request. It has to set one for every operation with a path, also when no file came.
    ///
    /// Its directory has to be private to the server, because others could exchange the file there.
    /// A write makes a new file that on Unix only its user can read. So open it by its path after
    /// the call: a handle from before the call still has the file that was removed.
    pub stand_in: Option<PathBuf>,
}

/// How the errors of the writer name what its caller can change.
struct Caller<'a> {
    /// `details.field` of an error.
    field: &'a str,
    /// The destination, as the caller writes it.
    name: &'a str,
    /// How to replace a file that exists.
    replace: &'static str,
}

const COMMAND_LINE: Caller<'_> = Caller {
    field: "out",
    name: "--out",
    replace: "add --force",
};

fn operation(field: &str) -> Caller<'_> {
    Caller {
        field,
        name: field,
        replace: "send `overwrite: true`",
    }
}

impl Files {
    /// Opens the regular file `path` for reading, but none of the store's database. `field` is the
    /// input field with the path.
    ///
    /// `check_size` is the rule for its size in bytes; its first argument is `field`. It is a first
    /// check only. A file can grow, and some say 0 and have content, so limit what you read too,
    /// with `Read::take`.
    pub fn open_source(
        &self,
        field: &str,
        path: &str,
        check_size: impl FnOnce(&str, u64) -> Result<()>,
    ) -> Result<File> {
        let source = match &self.stand_in {
            Some(stand_in) => stand_in,
            None => absolute(field, Path::new(path))?,
        };
        let unreadable = |error: io::Error| failed("read", field, &error).with_hint(CHECK_SOURCE);
        // Before it is opened, because opening or reading a pipe waits for its writer.
        let metadata = fs::metadata(source).map_err(unreadable)?;
        let canonical = source.canonicalize().map_err(unreadable)?;
        if !is_regular_file(&metadata, &canonical) {
            return Err(Error::io(format!("`{field}` is not a file")).with_hint(CHECK_SOURCE));
        }
        // Before it is opened as well: on Unix, closing any handle of a file drops all locks of
        // this process on it, SQLite's too, and another process could then write over its changes.
        if self.is_database(&canonical).map_err(unknown_home)? {
            return Err(database_in_use(field, field));
        }
        check_size(field, metadata.len())?;
        File::open(source).map_err(unreadable)
    }

    /// Creates the file `dest`, or `filename` in the directory `dest`, with what `write` writes.
    /// `field` is the input field with the path, beside a field `overwrite`.
    ///
    /// The content appears under its name when it is complete. Without `overwrite` an empty file
    /// claims the name just before, and stays if the process is killed at that moment. After an
    /// error there is no new file and an old one is unchanged. A file that is replaced hands its
    /// Unix mode on. Returns the path, with the separators of the platform. `filename` must be a
    /// name that is safe on every system.
    ///
    /// A stand-in is removed and created anew, and after an error there is none. `dest` and
    /// `overwrite` are then about a file of another machine and not judged, and `filename` is
    /// returned.
    pub fn write_dest(
        &self,
        field: &str,
        dest: &str,
        filename: &str,
        overwrite: bool,
        write: impl FnOnce(&mut File) -> Result<()>,
    ) -> Result<PathBuf> {
        self.write_to(field, dest, filename, overwrite, false, write)
    }

    /// Like `write_dest`, for a file with private data such as a copy of the store: on Unix only
    /// the user can read it, from the moment it is created, also when it replaces a file that
    /// others could read. On Windows the directory decides.
    pub fn write_private_dest(
        &self,
        field: &str,
        dest: &str,
        filename: &str,
        overwrite: bool,
        write: impl FnOnce(&mut File) -> Result<()>,
    ) -> Result<PathBuf> {
        self.write_to(field, dest, filename, overwrite, true, write)
    }

    fn write_to(
        &self,
        field: &str,
        dest: &str,
        filename: &str,
        overwrite: bool,
        is_private: bool,
        write: impl FnOnce(&mut File) -> Result<()>,
    ) -> Result<PathBuf> {
        // Joined to a directory, another name could lead out of it.
        let mut parts = Path::new(filename).components();
        let is_name = matches!(
            (parts.next(), parts.next()),
            (Some(Component::Normal(name)), None) if name == filename
        );
        if !is_name {
            return Err(Error::internal(
                "the name for an exported file is no file name",
            ));
        }
        if let Some(stand_in) = &self.stand_in {
            self.write_stand_in(field, stand_in, write)?;
            return Ok(filename.into());
        }
        let path = write_file(
            self,
            &operation(field),
            Path::new(dest),
            Some(filename),
            overwrite,
            is_private,
            write,
        )?;
        if cfg!(windows) {
            // Nothing is lost: `dest` and `filename` are text.
            return Ok(path.to_string_lossy().replace('/', r"\").into());
        }
        Ok(path)
    }

    /// Creates the file of `--out` with what `write` writes, under the rules for a destination.
    /// `force` replaces a file that exists. A stand-in has no effect.
    ///
    /// The path is checked before `write` runs, and the file gets its name after it. So `write` can
    /// make the call whose result it writes.
    pub fn write_out(
        &self,
        path: &Path,
        force: bool,
        write: impl FnOnce(&mut File) -> Result<()>,
    ) -> Result<()> {
        write_file(self, &COMMAND_LINE, path, None, force, false, write).map(drop)
    }

    /// The error for a file that the `write` of `write_dest` could not write to, such as on a full
    /// disk. Its hint names the disk to look at: with a stand-in, that of the store.
    pub fn write_failed(&self, field: &str, error: &io::Error) -> Error {
        let hint = match self.stand_in {
            Some(_) => CHECK_STORE_DISK,
            None => CHECK_DEST,
        };
        failed("write", field, error).with_hint(hint)
    }

    fn write_stand_in(
        &self,
        field: &str,
        stand_in: &Path,
        write: impl FnOnce(&mut File) -> Result<()>,
    ) -> Result<()> {
        let unwritable = |error: io::Error| self.write_failed(field, &error);
        // Before the file, so that it is dropped later: Windows does not remove an open file.
        let mut unfinished = Unfinished(None);
        // A file that is opened as it is could be a link, and the content would go to its target.
        let mut file = retry_transient(|| match fs::remove_file(stand_in) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
            _ => create_new(stand_in, Some(0o600)),
        })
        .map_err(unwritable)?;
        unfinished.0 = Some(stand_in);
        write(&mut file)?;
        file.sync_all().map_err(unwritable)?;
        unfinished.0 = None;
        Ok(())
    }

    /// Whether this resolved path leads to a file of the store's database or to the place of one.
    fn is_database(&self, path: &Path) -> io::Result<bool> {
        let database = self.home.root().join(self.database);
        // Once, and kept open while the others are compared with it.
        #[cfg(windows)]
        let found = identity(path);
        // The home can have a link to the database. SQLite then keeps the other files beside the
        // real one, or beside the link, depending on the system.
        for base in [place(&database)?, database] {
            for suffix in ["", "-wal", "-shm", "-journal"] {
                let mut file = base.clone().into_os_string();
                file.push(suffix);
                let file = place(Path::new(&file))?;
                #[cfg(windows)]
                if found.is_some() && found == identity(&file) {
                    return Ok(true);
                }
                if is_same_file(path, &file) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

/// The path of an unfinished file, if there is one. It is removed on drop, also by a panic.
struct Unfinished<'a>(Option<&'a Path>);

impl Drop for Unfinished<'_> {
    fn drop(&mut self) {
        if let Some(path) = self.0 {
            remove(path, |_| true);
        }
    }
}

/// Creates a file, on Unix with at most this mode from the first moment.
fn create_new(path: &Path, mode: Option<u32>) -> io::Result<File> {
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if let Some(mode) = mode {
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    options.open(path)
}

/// The permissions of what is at a path, which its replacement gets. Only Unix has them.
fn mode_of(path: &Path) -> Option<u32> {
    #[cfg(unix)]
    return fs::metadata(path)
        .ok()
        .map(|found| std::os::unix::fs::PermissionsExt::mode(&found.permissions()) & 0o777);
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Creates the file `path` or, when that is a directory, `filename` in it.
fn write_file(
    files: &Files,
    caller: &Caller<'_>,
    path: &Path,
    filename: Option<&str>,
    overwrite: bool,
    is_private: bool,
    write: impl FnOnce(&mut File) -> Result<()>,
) -> Result<PathBuf> {
    let home = files.home.root();
    let mut target = absolute(caller.field, path)?.to_owned();
    let last = path.as_os_str().as_encoded_bytes().last();
    if target.is_dir() {
        let Some(filename) = filename else {
            return Err(if is_in_home(home, &target) {
                inside_home(caller)
            } else {
                not_a_file(caller)
            });
        };
        target.push(filename);
    } else if last.is_some_and(|last| std::path::is_separator(char::from(*last))) {
        return Err(no_directory(home, caller, path));
    }
    // Windows would create the file before the colon and write to a hidden stream of it, and it
    // would leave out dots and spaces at the end.
    let name = target.file_name().unwrap_or_default().as_encoded_bytes();
    if cfg!(windows) && (name.contains(&b':') || matches!(name.last(), Some(b'.' | b' '))) {
        return Err(Error::invalid_input(
            caller.field,
            format!(
                "the file name in `{}` must not contain `:` or end with a dot or a space",
                caller.name
            ),
        )
        .with_hint("Choose another file name."));
    }
    let unwritable = |error: io::Error| failed("write", caller.name, &error).with_hint(CHECK_DEST);

    let parent = target.parent().unwrap_or(&target);
    // With a separator at the end, because Windows finds a directory whose name is given with a
    // space at the end, but nothing in it.
    if !parent.join("").is_dir() {
        return Err(no_directory(home, caller, parent));
    }
    let directory = parent.canonicalize().map_err(unwritable)?;
    let resolved = directory.join(target.file_name().unwrap_or_default());
    let root = place(home).map_err(unknown_home)?;
    // A client of a remote store has no store that this could protect. But a file at the place of
    // its home, or above it, would be in the way of a later store.
    if is_within(&resolved, &root) || is_within(&root, &resolved) {
        return Err(inside_home(caller));
    }
    if files.is_database(&resolved).map_err(unknown_home)? {
        return Err(database_in_use(caller.field, caller.name));
    }
    refuse_non_file(caller, &target)?;

    let temp_name = format!("{}{}.tmp", files.temporary, Uuid::now_v7());
    let temp = parent.join(&temp_name);
    let mode = if is_private {
        Some(0o600)
    } else if overwrite {
        mode_of(&target)
    } else {
        None
    };
    // Before the file, so that it is dropped later: Windows does not remove an open file.
    let mut unfinished = Unfinished(None);
    let mut file = create_new(&temp, mode).map_err(unwritable)?;
    unfinished.0 = Some(&temp);
    #[cfg(unix)]
    if let Some(mode) = mode {
        // The umask may have taken rights away. Without them the file is only more private.
        let all = std::os::unix::fs::PermissionsExt::from_mode(mode);
        let _ = file.set_permissions(all);
    }
    if shows_in_home(home, &directory, &temp_name) {
        return Err(inside_home(caller));
    }
    // Only now, so that a file of the store is not reported as one that can be replaced.
    check_existing(caller, &target, overwrite)?;
    write(&mut file)?;
    file.sync_all().map_err(unwritable)?;
    // Windows does not rename an open file.
    drop(file);
    place_file(caller, &temp, &target, overwrite)?;
    Ok(target)
}

/// Whether `target` names a Windows device namespace path such as `C:\dir\NUL`.
fn is_windows_device(target: &Path) -> bool {
    cfg!(windows)
        && std::path::absolute(target).is_ok_and(|abs| {
            matches!(
                abs.components().next(),
                Some(Component::Prefix(prefix))
                    if matches!(prefix.kind(), Prefix::DeviceNS(_))
            )
        })
}

/// Whether `metadata` and `target` describe a regular file on disk, not a directory or device.
fn is_regular_target(metadata: &Metadata, target: &Path) -> bool {
    metadata.is_file()
        && (!cfg!(windows)
            || match target.canonicalize() {
                Ok(canonical) => is_on_disk(&canonical),
                Err(_) => true,
            })
}

/// What exists at a destination path before a write replaces or claims it.
enum TargetKind {
    Missing,
    Regular(Metadata),
    Symlink,
}

/// Inspects `target`, refusing devices and non-file targets.
///
/// When `defer_errors` is true, non-`NotFound` lookup errors are treated as `Missing` so that
/// `shows_in_home` runs before reporting them.
fn inspect_target(caller: &Caller<'_>, target: &Path, defer_errors: bool) -> Result<TargetKind> {
    if is_windows_device(target) {
        return Err(not_a_file(caller));
    }
    let metadata = match retry_transient(|| fs::symlink_metadata(target)) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound || defer_errors => {
            return Ok(TargetKind::Missing);
        }
        // A name that cannot be looked up, such as one that is too long, cannot be created either.
        Err(error) => return Err(failed("write", caller.name, &error).with_hint(CHECK_DEST)),
    };
    if metadata.is_symlink() {
        // A link counts as a file and is replaced itself, unless its target exists and is not a file.
        match retry_transient(|| fs::metadata(target)) {
            Ok(pointed) if !is_regular_target(&pointed, target) => Err(not_a_file(caller)),
            Ok(_) => Ok(TargetKind::Symlink),
            Err(error) if error.kind() == ErrorKind::NotFound || defer_errors => {
                Ok(TargetKind::Symlink)
            }
            Err(error) => Err(failed("write", caller.name, &error).with_hint(CHECK_DEST)),
        }
    } else if is_regular_target(&metadata, target) {
        Ok(TargetKind::Regular(metadata))
    } else {
        Err(not_a_file(caller))
    }
}

/// Refuses a target that exists and is not a regular file, before creating a temporary file.
fn refuse_non_file(caller: &Caller<'_>, target: &Path) -> Result<()> {
    inspect_target(caller, target, true).map(drop)
}

/// Refuses a target that exists, unless it is a writable file to overwrite.
fn check_existing(caller: &Caller<'_>, target: &Path, overwrite: bool) -> Result<()> {
    let target_kind = inspect_target(caller, target, false)?;
    match target_kind {
        TargetKind::Missing => Ok(()),
        TargetKind::Regular(metadata)
            if overwrite && cfg!(windows) && metadata.permissions().readonly() =>
        {
            Err(
                Error::io(format!("the file of `{}` is read-only", caller.name)).with_hint(
                    format!(
                        "Remove the read-only attribute or choose another `{}`.",
                        caller.name
                    ),
                ),
            )
        }
        TargetKind::Regular(_) | TargetKind::Symlink if overwrite => Ok(()),
        TargetKind::Regular(_) | TargetKind::Symlink => Err(file_exists(caller)),
    }
}

/// Gives a finished file its name.
fn place_file(caller: &Caller<'_>, temp: &Path, target: &Path, overwrite: bool) -> Result<()> {
    let refused = |error: io::Error| match error.kind() {
        ErrorKind::AlreadyExists if !overwrite => file_exists(caller),
        _ => failed("write", caller.name, &error).with_hint(CHECK_DEST),
    };
    if !overwrite {
        // A rename replaces what is there. An empty file that only one caller can create claims
        // the name first; a link would do the same, but not on every USB stick.
        // The empty file stays behind only if the process is killed between these two steps, or if
        // another program keeps it open for longer than the retries wait.
        // While another caller's rename replaces its claim, Windows denies access to the name.
        retry_transient(|| File::create_new(target)).map_err(refused)?;
    }
    retry_transient(|| {
        // Others can write to the claim or replace it while this waits. What cannot be told apart
        // from the claim is replaced: another empty file, and one that arrives after this check.
        if !overwrite && fs::symlink_metadata(target).is_ok_and(|found| !is_claim(&found)) {
            return Err(ErrorKind::AlreadyExists.into());
        }
        fs::rename(temp, target)
    })
    .map_err(|error| {
        if !overwrite {
            remove(target, is_claim);
        }
        refused(error)
    })
}

/// Removes a file of a failed export while it `is_ours`.
///
/// Best effort: the error that made the export fail is the one to report.
fn remove(path: &Path, is_ours: impl Fn(&Metadata) -> bool) {
    let _ = retry_transient(|| {
        if is_ours(&fs::symlink_metadata(path)?) {
            fs::remove_file(path)
        } else {
            Ok(())
        }
    });
}

/// Whether this is still the empty file that claims a name.
///
/// Another export with `overwrite` may have replaced it with its finished file. Such a file is lost
/// only if it is empty itself, or if it arrives between this check and the removal.
fn is_claim(metadata: &Metadata) -> bool {
    metadata.is_file() && metadata.len() == 0
}

/// What tells a file apart on Windows, if it can be read, such as not of one that does not exist.
/// Where a file system gives two files the same index, one is refused as the other: the safe side.
///
/// It opens the file, which unlike on Unix leaves SQLite's locks alone: they belong to its handles.
#[cfg(windows)]
fn identity(path: &Path) -> Option<same_file::Handle> {
    retry_transient(|| same_file::Handle::from_path(path)).ok()
}

/// Whether two resolved paths are the same place, or on Unix lead to the same file: a hard link
/// and a second mount do not show in the path.
fn is_same_file(path: &Path, other: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        let identity = |path| fs::metadata(path).map(|found| (found.dev(), found.ino()));
        if let (Ok(one), Ok(two)) = (identity(path), identity(other))
            && one == two
        {
            return true;
        }
    }
    folded(path) == folded(other)
}

/// Whether the resolved path `inner` is `outer` or below it.
fn is_within(inner: &Path, outer: &Path) -> bool {
    folded(inner).starts_with(folded(outer))
}

/// A resolved path as it is compared: Windows ignores the case of names, also of those that do not
/// exist yet and so have no case of their own.
fn folded(path: &Path) -> PathBuf {
    if cfg!(windows) {
        return path.to_string_lossy().to_lowercase().into();
    }
    path.to_owned()
}

/// Where a path leads, also when it does not exist: its nearest ancestor that exists without links,
/// and the rest with `..` resolved.
fn place(path: &Path) -> io::Result<PathBuf> {
    for ancestor in path.ancestors() {
        let mut resolved = match retry_transient(|| ancestor.canonicalize()) {
            Ok(resolved) => resolved,
            // What is there is a link to nowhere, and a later file could be anywhere.
            Err(error)
                if error.kind() != ErrorKind::NotFound
                    || fs::symlink_metadata(ancestor).is_ok_and(|found| found.is_symlink()) =>
            {
                return Err(error);
            }
            Err(_) => continue,
        };
        let rest = path.strip_prefix(ancestor).unwrap_or(Path::new(""));
        let mut goes_up = false;
        for component in rest.components() {
            match component {
                Component::ParentDir => {
                    goes_up = true;
                    resolved.pop();
                }
                Component::Normal(name) => resolved.push(name),
                _ => {}
            }
        }
        // Beside what does not exist there can be something that does.
        return if goes_up {
            place(&resolved)
        } else {
            Ok(resolved)
        };
    }
    Err(ErrorKind::NotFound.into())
}

/// Whether what has this metadata and canonical path is a regular file.
fn is_regular_file(metadata: &Metadata, canonical: &Path) -> bool {
    // The metadata of Windows calls a pipe a file.
    metadata.is_file() && (!cfg!(windows) || is_on_disk(canonical))
}

/// Whether a canonical Windows path names a file on a disk or a share, not a pipe or a device.
fn is_on_disk(path: &Path) -> bool {
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    match prefix.kind() {
        Prefix::VerbatimDisk(_) => true,
        // The two shares through which a computer offers its pipes.
        Prefix::VerbatimUNC(_, share) => {
            !share.eq_ignore_ascii_case("pipe") && !share.eq_ignore_ascii_case("ipc$")
        }
        _ => false,
    }
}

/// Whether the new file `name` in `directory` is also found in the home.
///
/// A share or a mount gives a directory a second path, which its text does not show. One that
/// starts at the home, at a directory in it or one level deeper is noticed, and everything below.
fn shows_in_home(home: &Path, directory: &Path, name: &str) -> bool {
    let mut starts = directories(home);
    let deeper: Vec<_> = starts.iter().flat_map(|start| directories(start)).collect();
    starts.extend(deeper);
    starts.push(home.to_owned());
    directory
        .ancestors()
        .filter_map(|ancestor| directory.strip_prefix(ancestor).ok())
        .any(|rest| {
            starts
                .iter()
                .any(|start| start.join(rest).join(name).exists())
        })
}

/// The directories in a directory and the links, which can lead to one.
fn directories(path: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(path).into_iter().flatten().flatten();
    entries
        .filter(|entry| {
            entry
                .file_type()
                .is_ok_and(|kind| kind.is_dir() || kind.is_symlink())
        })
        .map(|entry| entry.path())
        .collect()
}

/// Whether the canonical path of what exists there is inside the home.
fn is_in_home(home: &Path, path: &Path) -> bool {
    let root = home.canonicalize();
    root.is_ok_and(|root| path.canonicalize().is_ok_and(|path| path.starts_with(root)))
}

fn inside_home(caller: &Caller<'_>) -> Error {
    Error::invalid_input(
        caller.field,
        format!(
            "`{}` must not be inside the directory of the store",
            caller.name
        ),
    )
    .with_hint("Choose a directory outside of it.")
}

fn database_in_use(field: &str, name: &str) -> Error {
    Error::invalid_input(
        field,
        format!("`{name}` must not be a file of the store's database"),
    )
    .with_hint("Choose another file; the database is in use.")
}

/// Nothing is read or written when it is not known what to protect.
fn unknown_home(error: io::Error) -> Error {
    Error::io(format!(
        "the place of the store cannot be looked up: {error}"
    ))
    .with_hint("Check the directory that is set for the store, and that its disk is there.")
}

/// The error for a directory that does not exist, which nobody should create in the store.
fn no_directory(home: &Path, caller: &Caller<'_>, directory: &Path) -> Error {
    // With a separator at the end, as in `write_file`.
    let mut existing = directory.ancestors().filter(|path| path.join("").is_dir());
    if existing.next().is_some_and(|path| is_in_home(home, path)) {
        return inside_home(caller);
    }
    Error::io(format!("the directory of `{}` does not exist", caller.name)).with_hint(NO_DIRECTORY)
}

fn not_a_file(caller: &Caller<'_>) -> Error {
    Error::io(format!(
        "`{}` names something that exists and is not a file",
        caller.name
    ))
    .with_hint(format!("Give the path of a file for `{}`.", caller.name))
}

/// Accepts an absolute path on a drive, without a call to the file system: Windows offers the
/// sign-in of the user to the machine of a share as soon as it is asked about a path there.
///
/// The path is judged and used as it was sent. One that starts with a drive stays on that drive
/// however Windows reads the rest: `..` cannot leave the root of a drive, and the long form is
/// taken literally. So the path and every ancestor of it are there. Nothing else is accepted.
fn absolute<'a>(field: &str, path: &'a Path) -> Result<&'a Path> {
    if !path.is_absolute() {
        return Err(
            Error::invalid_input(field, format!("`{field}` must be an absolute path"))
                .with_hint("Send the full path of the file, starting at the root of the disk."),
        );
    }
    // Other systems have no prefix.
    let is_elsewhere = matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    );
    if is_elsewhere {
        return Err(Error::invalid_input(
            field,
            format!("`{field}` must be on a local disk; a share or a device is not opened"),
        )
        .with_hint(
            r"Send a path that starts with a drive, such as `C:\dir\file`. For a share, copy the file to a local disk or map the share to a drive letter first.",
        ));
    }
    Ok(path)
}

fn file_exists(caller: &Caller<'_>) -> Error {
    Error::conflict(
        "file_exists",
        format!("the file of `{}` exists already", caller.name),
    )
    .with_hint(format!(
        "Choose another `{}`, or {} to replace the file.",
        caller.name, caller.replace
    ))
}

/// The text of the system names no path, and neither does this error.
fn failed(action: &str, name: &str, error: &io::Error) -> Error {
    Error::io(format!("cannot {action} the file of `{name}`: {error}"))
}

/// Repeats an access to a file that Windows denies for a moment: while a virus
/// scanner has the file open, for example.
pub fn retry_transient<T>(mut access: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut attempt = 1;
    loop {
        match access() {
            Err(error) if is_transient(&error) && attempt < ACCESS_ATTEMPTS => {
                #[cfg(test)]
                crate::database::before_retry::run();
                thread::sleep(Duration::from_millis(10 * attempt));
                attempt += 1;
            }
            result => return result,
        }
    }
}

fn is_transient(error: &io::Error) -> bool {
    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    cfg!(windows)
        && matches!(
            error.raw_os_error(),
            Some(ACCESS_DENIED | SHARING_VIOLATION)
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use crate::database::before_retry;
    use crate::error::ErrorCode;
    use crate::home::Place;

    fn home(root: PathBuf) -> Home {
        let place = Place {
            variable: "DODAI_UNUSED",
            directory: "unused",
        };
        Home::resolve(Some(root), place).unwrap()
    }

    fn files(home: &Home) -> Files {
        Files {
            home: home.clone(),
            database: "toy.db",
            temporary: ".toy-",
            stand_in: None,
        }
    }

    fn write_dest(
        home: &Home,
        dest: &str,
        filename: &str,
        overwrite: bool,
        write: impl FnOnce(&mut File) -> Result<()>,
    ) -> Result<PathBuf> {
        files(home).write_dest("dest", dest, filename, overwrite, write)
    }

    fn write_out(
        home: &Home,
        path: &Path,
        force: bool,
        write: impl FnOnce(&mut File) -> Result<()>,
    ) -> Result<()> {
        files(home).write_out(path, force, write)
    }

    /// A home, and a directory beside it for the files of a caller.
    fn setup() -> (tempfile::TempDir, Home, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let home = self::home(dir.path().join("home"));
        fs::create_dir_all(home.root()).unwrap();
        let folder = dir.path().join("papers");
        fs::create_dir(&folder).unwrap();
        (dir, home, folder)
    }

    #[test]
    fn the_errors_of_an_operation_name_its_fields() {
        let (_dir, home, folder) = setup();
        let old = folder.join("old");
        fs::write(&old, "old").unwrap();
        fs::create_dir(folder.join("sub")).unwrap();
        let missing = folder.join("missing");
        let export = |dest: &Path, filename: &str| {
            let dest = dest.to_str().unwrap();
            let error = write_dest(&home, dest, filename, false, |_| panic!("called")).unwrap_err();
            (error.message().to_owned(), error.hint().unwrap().to_owned())
        };
        for (dest, message, hint) in [
            (
                old.clone(),
                "the file of `dest` exists already",
                "Choose another `dest`, or send `overwrite: true` to replace the file.",
            ),
            (
                folder.clone(),
                "`dest` names something that exists and is not a file",
                "Give the path of a file for `dest`.",
            ),
            (
                home.root().join("x"),
                "`dest` must not be inside the directory of the store",
                "Choose a directory outside of it.",
            ),
            (
                missing.join("x"),
                "the directory of `dest` does not exist",
                "Create the directory first, or choose an existing one.",
            ),
            (
                PathBuf::from("x"),
                "`dest` must be an absolute path",
                "Send the full path of the file, starting at the root of the disk.",
            ),
        ] {
            assert_eq!(export(&dest, "sub"), (message.to_owned(), hint.to_owned()));
        }
        if cfg!(windows) {
            let (message, hint) = export(&folder.join("ab:c"), "f");
            assert_eq!(
                message,
                "the file name in `dest` must not contain `:` or end with a dot or a space"
            );
            assert_eq!(hint, "Choose another file name.");
        }
    }

    #[test]
    fn the_errors_of_the_command_line_name_its_options() {
        let (_dir, home, folder) = setup();
        let old = folder.join("old");
        fs::write(&old, "old").unwrap();
        let export = |path: &Path, force| {
            let error = write_out(&home, path, force, |_| panic!("called")).unwrap_err();
            let hint = error.hint().unwrap();
            for text in [error.message(), hint] {
                assert!(
                    !text.contains("dest") && !text.contains("overwrite"),
                    "{text}"
                );
            }
            (error.code(), hint.to_owned())
        };
        assert_eq!(
            export(&old, false),
            (
                ErrorCode::CONFLICT,
                "Choose another `--out`, or add --force to replace the file.".to_owned()
            )
        );
        for force in [false, true] {
            assert_eq!(
                export(&folder, force),
                (
                    ErrorCode::IO,
                    "Give the path of a file for `--out`.".to_owned()
                )
            );
            assert_eq!(export(home.root(), force).0, ErrorCode::INVALID_INPUT);
            // A name that is too long is noticed before `write` runs.
            assert_eq!(
                export(&folder.join("x".repeat(300)), force).0,
                ErrorCode::IO
            );
        }
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    }

    // `\\localhost\C$` opens only for administrators. Elsewhere this test checks nothing.
    #[cfg(windows)]
    #[test]
    fn a_home_with_a_share_name_is_protected_at_its_drive_letter() {
        let (_dir, local, _) = setup();
        let database = local.root().join("toy.db");
        fs::write(&database, "x").unwrap();
        let (drive, rest) = local.root().to_str().unwrap().split_once(r":\").unwrap();
        let share = PathBuf::from(format!(r"\\localhost\{drive}$\{rest}"));
        if fs::metadata(&share).is_err() {
            eprintln!("skipped: the share of the drive cannot be opened");
            return;
        }
        let shared = self::home(share);
        let text = database.to_str().unwrap();
        for error in [
            files(&shared)
                .open_source("path", text, |_, _| Ok(()))
                .unwrap_err(),
            write_out(&shared, &database, true, |_| panic!("called")).unwrap_err(),
            write_out(&shared, &local.root().join("new"), false, |_| {
                panic!("called")
            })
            .unwrap_err(),
        ] {
            assert_eq!(error.code(), ErrorCode::INVALID_INPUT, "{error}");
        }
        assert_eq!(fs::read_dir(local.root()).unwrap().count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn a_hard_link_that_is_held_for_a_moment_is_still_refused() {
        use std::os::windows::fs::OpenOptionsExt;

        let (_dir, home, folder) = setup();
        fs::write(home.root().join("toy.db"), "x").unwrap();
        let hard = folder.join("hard");
        fs::hard_link(home.root().join("toy.db"), &hard).unwrap();
        // Shared with nobody, as by a scanner.
        let held = File::options().read(true).share_mode(0).open(&hard);
        let held = held.unwrap();
        let open = || files(&home).open_source("path", hard.to_str().unwrap(), |_, _| Ok(()));
        let error = before_retry::call(move || drop(held), open).unwrap_err();
        assert_eq!(error.code(), ErrorCode::INVALID_INPUT, "{error}");
    }

    #[test]
    fn a_home_that_does_not_exist_protects_nothing() {
        use std::io::{Read, Write};

        let (dir, _, folder) = setup();
        let home = self::home(dir.path().join("none"));
        let path = folder.join("a");
        let text = path.to_str().unwrap();
        write_out(&home, &path, false, |file| {
            file.write_all(b"out").map_err(|e| Error::io(e.to_string()))
        })
        .unwrap();
        let mut read = String::new();
        files(&home)
            .open_source("path", text, |_, _| Ok(()))
            .unwrap()
            .read_to_string(&mut read)
            .unwrap();
        assert_eq!(read, "out");
        write_dest(&home, text, "f", true, |_| Ok(())).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"");

        // The directory of a destination is not created, not even the home.
        let inside = home.root().join("a");
        let error = write_out(&home, &inside, false, |_| panic!("called")).unwrap_err();
        assert_eq!(error.code(), ErrorCode::IO);
        assert!(!home.root().exists());
    }

    #[test]
    fn the_place_of_a_home_that_does_not_exist_is_kept_free() {
        let (dir, _, _) = setup();
        let above = dir.path().join("gone");
        let home = self::home(above.join("home"));
        let direct = self::home(above.clone());
        for home in [&home, &direct] {
            for force in [false, true] {
                let text = above.to_str().unwrap();
                for (error, field) in [
                    (write_out(home, &above, force, |_| panic!("called")), "out"),
                    (
                        write_dest(home, text, "f", force, |_| panic!("called")).map(drop),
                        "dest",
                    ),
                ] {
                    let error = error.unwrap_err();
                    assert_eq!(error.code(), ErrorCode::INVALID_INPUT);
                    assert_eq!(error.details()["field"], field);
                }
            }
        }
        assert!(!above.exists());
        // Other ways to write the same place.
        fs::create_dir(dir.path().join("sub")).unwrap();
        let mut others = vec![
            (home.clone(), dir.path().join("sub").join("..").join("gone")),
            // `a` does not exist either, and `sub` does.
            (
                self::home(dir.path().join("a").join("..").join("sub").join("gone")),
                dir.path().join("sub").join("gone"),
            ),
        ];
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(dir.path().join("sub"), &link).unwrap();
            let below = self::home(link.join("gone").join("home"));
            others.push((below, dir.path().join("sub").join("gone")));
            // The link is found only after the `..` beside what does not exist.
            let up = self::home(dir.path().join("a").join("..").join("link").join("gone"));
            others.push((up, dir.path().join("sub").join("gone")));
        }
        if cfg!(windows) {
            others.push((home.clone(), dir.path().join("GONE")));
        }
        for (home, path) in others {
            let error = write_out(&home, &path, true, |_| panic!("called")).unwrap_err();
            assert_eq!(error.code(), ErrorCode::INVALID_INPUT, "{path:?}");
            assert!(!path.exists());
        }
        // A name that only begins the same is another place.
        write_out(&home, &dir.path().join("go"), false, |_| Ok(())).unwrap();
    }

    #[test]
    fn a_home_that_cannot_be_looked_up_is_an_error() {
        let (dir, _, folder) = setup();
        // A name that is too long is another error than one that is not there.
        let home = self::home(dir.path().join("x".repeat(300)));
        let path = folder.join("a");
        for error in [
            write_out(&home, &path, false, |_| panic!("called")).unwrap_err(),
            write_dest(&home, path.to_str().unwrap(), "f", false, |_| {
                panic!("called")
            })
            .unwrap_err(),
        ] {
            assert_eq!(error.code(), ErrorCode::IO);
        }
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_home_that_is_a_link_to_nowhere_cannot_be_judged() {
        let (dir, _, folder) = setup();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(folder.join("gone"), &link).unwrap();
        let home = self::home(link);
        let source = folder.join("a");
        fs::write(&source, "a").unwrap();
        for path in [folder.join("gone"), folder.join("other")] {
            let error = write_out(&home, &path, true, |_| panic!("called")).unwrap_err();
            assert_eq!(error.code(), ErrorCode::IO);
            assert!(error.hint().unwrap().contains("set for the store"));
        }
        let text = source.to_str().unwrap();
        let error = files(&home).open_source("path", text, |_, _| Ok(()));
        assert_eq!(error.unwrap_err().code(), ErrorCode::IO);
    }

    #[test]
    fn a_failure_halfway_keeps_the_old_file() {
        use std::io::Write;

        fn fail(file: &mut File) -> Result<()> {
            file.write_all(b"half").unwrap();
            Err(Error::io("unplugged"))
        }
        let (_dir, home, folder) = setup();
        let (old, new) = (folder.join("old"), folder.join("new"));
        fs::write(&old, "old").unwrap();
        for path in [&old, &new] {
            let error = write_out(&home, path, true, fail).unwrap_err();
            assert_eq!(error.message(), "unplugged");
            let error = write_dest(&home, path.to_str().unwrap(), "f", true, fail).unwrap_err();
            assert_eq!(error.message(), "unplugged");
        }
        assert_eq!(fs::read(&old).unwrap(), b"old");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    }

    #[test]
    fn a_failed_rename_gives_the_name_back() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("a.txt");
        let error = place_file(
            &operation("dest"),
            &dir.path().join("missing"),
            &target,
            false,
        )
        .unwrap_err();
        assert_eq!(error.code(), ErrorCode::IO);
        assert!(!target.exists());
    }

    #[test]
    fn a_second_path_into_the_home_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let home = self::home(dir.path().join("home"));
        let fan_out = home.root().join("shelves").join("ab");
        fs::create_dir_all(&fan_out).unwrap();
        fs::write(fan_out.join("new"), "").unwrap();
        // As if the directory above the store, the home or its shelves were mounted there.
        let mount = dir.path().join("mount");
        for inside in ["home/shelves/ab", "shelves/ab", "ab"] {
            let directory = mount.join(inside);
            assert!(shows_in_home(home.root(), &directory, "new"), "{inside}");
            assert!(!shows_in_home(home.root(), &directory, "other"), "{inside}");
        }
        // Further inside, the rest of the path has to be the same.
        let deep = fan_out.join("1").join("2");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("deep"), "").unwrap();
        for inside in ["home/shelves/ab/1/2", "shelves/ab/1/2", "ab/1/2", "1/2"] {
            assert!(shows_in_home(home.root(), &mount.join(inside), "deep"));
        }
        assert!(shows_in_home(home.root(), &mount, "new"));
        assert!(!shows_in_home(home.root(), &mount, "other"));
    }

    #[test]
    fn a_mounted_directory_under_another_name_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let home = self::home(dir.path().join("home"));
        let fan_out = home.root().join("shelves").join("ab");
        fs::create_dir_all(&fan_out).unwrap();
        let marker = fan_out.join("new");
        fs::write(&marker, "").unwrap();
        let exports = dir.path().join("exports");
        assert!(shows_in_home(home.root(), &exports, "new"));
        assert!(!shows_in_home(home.root(), &exports, "other"));
        fs::remove_file(&marker).unwrap();
        assert!(!shows_in_home(home.root(), &exports, "new"));
    }

    #[cfg(unix)]
    #[test]
    fn a_device_or_link_to_a_device_is_not_replaced() {
        let (_dir, home, folder) = setup();
        let link = folder.join("link");
        std::os::unix::fs::symlink("/dev/null", &link).unwrap();
        for path in [link.as_path(), Path::new("/dev/null")] {
            for overwrite in [false, true] {
                for error in [
                    write_dest(&home, path.to_str().unwrap(), "f", overwrite, |_| {
                        panic!("called")
                    })
                    .unwrap_err(),
                    write_out(&home, path, overwrite, |_| panic!("called")).unwrap_err(),
                ] {
                    assert_eq!(error.code(), ErrorCode::IO);
                    assert!(error.message().contains("is not a file"), "{error}");
                    assert!(
                        error.hint().unwrap().contains("Give the path of a file"),
                        "{error}"
                    );
                }
            }
        }
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);

        // A dangling link and a link to a regular file still behave as existing files.
        let dangling = folder.join("dangling");
        std::os::unix::fs::symlink(folder.join("missing"), &dangling).unwrap();
        let regular_target = folder.join("target");
        fs::write(&regular_target, "target").unwrap();
        let regular_link = folder.join("regular_link");
        std::os::unix::fs::symlink(&regular_target, &regular_link).unwrap();

        for path in [&dangling, &regular_link] {
            let error = write_dest(&home, path.to_str().unwrap(), "f", false, |_| {
                panic!("called")
            })
            .unwrap_err();
            assert_eq!(error.code(), ErrorCode::CONFLICT);
            let error = write_out(&home, path, false, |_| panic!("called")).unwrap_err();
            assert_eq!(error.code(), ErrorCode::CONFLICT);
        }
        write_dest(&home, dangling.to_str().unwrap(), "f", true, |_| Ok(())).unwrap();
        assert!(fs::symlink_metadata(&dangling).unwrap().is_file());
        write_out(&home, &regular_link, true, |_| Ok(())).unwrap();
        assert!(fs::symlink_metadata(&regular_link).unwrap().is_file());
        assert_eq!(fs::read_to_string(&regular_target).unwrap(), "target");
    }

    #[cfg(windows)]
    #[test]
    fn a_device_path_in_a_directory_is_refused_as_not_a_file() {
        let (_dir, home, folder) = setup();
        let path = folder.join("NUL");
        for overwrite in [false, true] {
            for error in [
                write_dest(&home, path.to_str().unwrap(), "f", overwrite, |_| {
                    panic!("called")
                })
                .unwrap_err(),
                write_out(&home, &path, overwrite, |_| panic!("called")).unwrap_err(),
            ] {
                assert_eq!(error.code(), ErrorCode::IO);
                assert!(error.message().contains("is not a file"), "{error}");
                assert!(
                    error.hint().unwrap().contains("Give the path of a file"),
                    "{error}"
                );
            }
        }
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
    }

    #[test]
    fn only_an_empty_claim_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("a.txt");
        fs::write(&target, "").unwrap();
        remove(&target, is_claim);
        assert!(!target.exists());
        fs::write(&target, "theirs").unwrap();
        remove(&target, is_claim);
        assert_eq!(fs::read(&target).unwrap(), b"theirs");
    }

    /// Opens a file as a program does that does not let others delete or rename it.
    #[cfg(windows)]
    fn open_without_delete(path: &Path) -> File {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_SHARE_READ_WRITE: u32 = 0x3;
        File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ_WRITE)
            .open(path)
            .unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn a_name_denied_for_a_moment_is_waited_for() {
        use std::os::windows::fs::OpenOptionsExt;

        const DELETE: u32 = 0x0001_0000;
        const FILE_SHARE_DELETE: u32 = 0x4;
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
        let dir = tempfile::tempdir().unwrap();
        let (temp, target) = (dir.path().join("temp"), dir.path().join("a.txt"));
        fs::write(&temp, "new").unwrap();
        // A deleted file that is still open keeps its name, and access to it is denied. Nothing is
        // shared but the deletion, so that no other program can keep the file open for longer.
        let mut options = File::options();
        options
            .write(true)
            .access_mode(DELETE)
            .share_mode(FILE_SHARE_DELETE);
        let deleted = options
            .clone()
            .create_new(true)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .open(&target)
            .unwrap();
        let open = options.open(&target).unwrap();
        drop(deleted);
        let error = File::create_new(&target).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
        before_retry::call(
            move || drop(open),
            || place_file(&operation("dest"), &temp, &target, false),
        )
        .unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new");
    }

    #[cfg(windows)]
    #[test]
    fn a_rename_waits_until_other_programs_close_the_files() {
        for (held, overwrite) in [("temp", false), ("temp", true), ("a.txt", true)] {
            let dir = tempfile::tempdir().unwrap();
            let (temp, target) = (dir.path().join("temp"), dir.path().join("a.txt"));
            fs::write(&temp, "new").unwrap();
            if overwrite {
                fs::write(&target, "old").unwrap();
            }
            let open = open_without_delete(&dir.path().join(held));
            before_retry::call(
                move || drop(open),
                || place_file(&operation("dest"), &temp, &target, overwrite),
            )
            .unwrap();
            assert_eq!(fs::read(&target).unwrap(), b"new");
            assert!(!temp.exists());
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_removal_waits_until_other_programs_close_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        fs::write(&path, "").unwrap();
        let open = open_without_delete(&path);
        before_retry::call(move || drop(open), || remove(&path, is_claim));
        assert!(!path.exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_failed_export_removes_a_temporary_file_that_was_open() {
        use std::{cell::Cell, rc::Rc};

        let dir = tempfile::tempdir().unwrap();
        let home = self::home(dir.path().join("home"));
        let folder = dir.path().join("papers");
        fs::create_dir_all(home.root()).unwrap();
        fs::create_dir(&folder).unwrap();
        let open = Rc::new(Cell::new(None));
        let held = Rc::clone(&open);
        let export = || {
            write_dest(&home, folder.to_str().unwrap(), "a.txt", false, |_| {
                let temp = fs::read_dir(&folder).unwrap().next().unwrap().unwrap();
                held.set(Some(open_without_delete(&temp.path())));
                Err(Error::io("unplugged"))
            })
        };
        let error = before_retry::call(move || drop(open.take()), export).unwrap_err();
        assert_eq!(error.message(), "unplugged");
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn an_export_that_fails_after_the_retries_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let home = self::home(dir.path().join("home"));
        let folder = dir.path().join("papers");
        fs::create_dir_all(home.root()).unwrap();
        fs::create_dir(&folder).unwrap();
        let target = folder.join("a.txt");

        // The old file is open until the end: the temporary file is removed.
        fs::write(&target, "old").unwrap();
        let open = open_without_delete(&target);
        let export = || write_dest(&home, target.to_str().unwrap(), "f", true, |_| Ok(()));
        let error = before_retry::call(|| (), export).unwrap_err();
        assert_eq!(error.code(), ErrorCode::IO);
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        assert_eq!(fs::read(&target).unwrap(), b"old");
        drop(open);
        fs::remove_file(&target).unwrap();

        // The temporary file is open until the end: the empty file that claims the name is removed.
        let temp = dir.path().join("temp");
        fs::write(&temp, "new").unwrap();
        let _open = open_without_delete(&temp);
        let error = before_retry::call(
            || (),
            || place_file(&operation("dest"), &temp, &target, false),
        )
        .unwrap_err();
        assert_eq!(error.code(), ErrorCode::IO);
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
    }

    #[cfg(windows)]
    #[test]
    fn a_file_that_replaced_the_claim_is_kept() {
        // Whether the rename becomes possible while it is retried, or not.
        for released in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (temp, target) = (dir.path().join("temp"), dir.path().join("a.txt"));
            fs::write(&temp, "ours").unwrap();
            let mut open = Some(open_without_delete(&temp));
            let mut held = None;
            if !released {
                held = open.take();
            }
            let claim = target.clone();
            let replace = move || {
                fs::write(claim, "theirs").unwrap();
                drop(open);
            };
            let export = || place_file(&operation("dest"), &temp, &target, false);
            let error = before_retry::call(replace, export).unwrap_err();
            assert_eq!(error.details()["reason"], "file_exists");
            assert_eq!(fs::read(&target).unwrap(), b"theirs");
            drop(held);
        }
    }

    #[cfg(windows)]
    #[test]
    fn only_a_path_on_a_drive_is_accepted() {
        const RELATIVE: &str = "`path` must be an absolute path";
        const ELSEWHERE: &str = "`path` must be on a local disk; a share or a device is not opened";
        // Only text: nothing here reaches the file system.
        for (paths, refusal) in [
            (
                &[
                    r"C:\x",
                    "C:/x",
                    r"c:\x",
                    r"\\?\C:\x",
                    r"\\?\c:\x",
                    // A device, but of this computer.
                    r"C:\x\NUL",
                ][..],
                None,
            ),
            (
                &[
                    r"\\host.invalid\share\x",
                    "//host.invalid/share/x",
                    r"\/host.invalid\share\x",
                    r"\\host.invalid\share",
                    r"\\?\UNC\host.invalid\share\x",
                    r"\\?\unc\host.invalid\share\x",
                    "//?/UNC/host.invalid/share/x",
                    r"\\?\UNC/host.invalid/share/x",
                    r"\\.\UNC\host.invalid\share\x",
                    r"\\?\GLOBALROOT\Device\Mup\host.invalid\share\x",
                    r"\\.\pipe\x",
                    r"\\.\C:\x",
                    r"\\.\NUL",
                    r"\\?\Volume{0}\x",
                    r"\\?\C:/x",
                    // Shares by their text, although Windows reads some of them as a drive.
                    "//?/C:/x",
                    "//?/c:/x",
                    "//?/UNC/../C:/x",
                    "//?/C:/../UNC/host.invalid/share/x",
                    "//?/UNC/host.invalid/share/../../../Q:/missing/x",
                    // Windows leaves out the name of these shares.
                    r"\\host.invalid\.",
                    r"\\host.invalid\..",
                    r"\\host.invalid\...",
                    r"\\host.invalid\ ",
                    r"\\host.invalid\. ",
                    "//host.invalid/.",
                    "//host.invalid/..",
                    "//host.invalid/...",
                    "//host.invalid/ ",
                    "//host.invalid/./..",
                ],
                Some(ELSEWHERE),
            ),
            (
                &[
                    r"\\host.invalid",
                    r"\\host.invalid\",
                    r"\\host.invalid\\share\x",
                    r"\\\host.invalid\share\x",
                    r"\??\UNC\host.invalid\share\x",
                    "C:x",
                    r"\x",
                ],
                Some(RELATIVE),
            ),
        ] {
            for path in paths {
                let error = absolute("path", Path::new(path)).err();
                assert_eq!(error.as_ref().map(Error::message), refusal, "{path}");
                let code = error.as_ref().map(Error::code);
                assert_eq!(code, refusal.map(|_| ErrorCode::INVALID_INPUT), "{path}");
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn an_accepted_path_is_returned_unchanged() {
        // The writer refuses such names, so it has to see them.
        for path in [r"C:\x.", r"C:\x ", "C:/a/../x ", r"\\?\C:\x.", r"\\?\C:\x "] {
            let used = absolute("path", Path::new(path)).unwrap();
            assert_eq!(used.as_os_str(), path);
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_read_only_target_is_refused_before_writing() {
        let (_dir, home, folder) = setup();
        let target = folder.join("locked.txt");
        fs::write(&target, "old").unwrap();
        let mut permissions = fs::metadata(&target).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&target, permissions).unwrap();

        let error = write_dest(&home, target.to_str().unwrap(), "f", true, |_| {
            panic!("write must not run for a read-only target")
        })
        .unwrap_err();
        assert_eq!(error.code(), ErrorCode::IO);
        assert!(error.message().contains("read-only"), "{error}");
        assert!(error.hint().unwrap().contains("`dest`"), "{error}");

        let error = write_out(&home, &target, true, |_| {
            panic!("write must not run for a read-only target")
        })
        .unwrap_err();
        assert_eq!(error.code(), ErrorCode::IO);
        assert!(error.hint().unwrap().contains("`--out`"), "{error}");
        assert_eq!(fs::read(&target).unwrap(), b"old");

        // Clear read-only so tempdir cleanup succeeds cleanly.
        let mut permissions = fs::metadata(&target).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(&target, permissions).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_share_is_refused_with_a_hint() {
        for field in ["path", "dest", "out"] {
            let path = Path::new(r"\\host.invalid\share\x");
            let error = absolute(field, path).unwrap_err();
            assert_eq!(error.code(), ErrorCode::INVALID_INPUT);
            assert_eq!(error.details()["field"], field);
            assert_eq!(
                error.message(),
                format!("`{field}` must be on a local disk; a share or a device is not opened")
            );
            assert_eq!(
                error.hint().unwrap(),
                "Send a path that starts with a drive, such as `C:\\dir\\file`. For a share, copy \
                 the file to a local disk or map the share to a drive letter first."
            );
        }
    }

    #[test]
    fn a_directory_is_not_a_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap();
        assert!(!is_regular_file(&fs::metadata(&path).unwrap(), &path));
    }

    #[cfg(windows)]
    #[test]
    fn pipes_and_devices_are_not_regular_files() {
        // Windows gives a pipe on a share the metadata of a file.
        let file = tempfile::NamedTempFile::new().unwrap();
        let metadata = fs::metadata(file.path()).unwrap();
        for (path, expected) in [
            (r"\\?\C:\a.txt", true),
            (r"\\?\UNC\host.invalid\share\a.txt", true),
            (r"\\?\UNC\host.invalid\pipe\name", false),
            (r"\\?\UNC\host.invalid\PIPE\name", false),
            (r"\\?\UNC\host.invalid\IPC$\name", false),
            (r"\\?\pipe\name", false),
            (r"\\.\pipe\name", false),
        ] {
            let regular = is_regular_file(&metadata, Path::new(path));
            assert_eq!(regular, expected, "{path}");
        }
    }
}
