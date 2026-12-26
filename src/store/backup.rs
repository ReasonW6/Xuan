//! The history as one file that can be read with a password, on any computer.
//!
//! It is a history like any other, but for its key: that is in the file as well, encrypted with the
//! password. See ADR 0009.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};

use super::{Entry, Format, Hue, Store, count_formats, write_payload};
use crate::clipboard::Content;
use crate::crypt::{self, Key};
use crate::win::{self, Result};

/// The ending of its name.
pub const ENDING: &str = "xuan";
/// Whoever gets hold of the file can try as many passwords as they want.
pub const SHORTEST_PASSWORD: usize = 8;
/// What OWASP recommends for PBKDF2 with HMAC-SHA-256.
const ROUNDS: u64 = if cfg!(test) { 1000 } else { 600_000 };
/// A damaged file must not keep the panel busy forever.
const MOST_ROUNDS: u64 = 20_000_000;
/// Later versions that write something else count on.
const VERSION: i64 = 1;

/// Takes the place of a name that cannot be read. What is in the group should still stay together.
const NAMELESS: &str = "名称已损坏";
const WRONG_FILE: &str = "这不是 Xuan 的备份文件";
pub const WRONG_PASSWORD: &str = "密码不正确";

/// What restoring has done.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Restored {
    /// Entries that were not there before.
    pub added: usize,
    /// Entries that were there already.
    pub known: usize,
    /// Entries of the backup that could not be read.
    pub damaged: usize,
}

/// Writes everything that is in the history into `file`, which is replaced only when that is done.
pub fn write(store: &Store, file: &Path, password: &str) -> Result<()> {
    let mut partial = file.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    remove(&partial)?;
    let result = write_new(store, &partial, password).and_then(|()| {
        std::fs::rename(&partial, file)?;
        Ok(())
    });
    if result.is_err() {
        let _ = remove(&partial);
    }
    result
}

fn remove(file: &Path) -> Result<()> {
    match std::fs::remove_file(file) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

fn write_new(store: &Store, file: &Path, password: &str) -> Result<()> {
    let mut salt = [0; 16];
    crypt::random(&mut salt)?;
    let wrapped = store
        .key
        .wrap(&Key::from_password(password, &salt, ROUNDS)?)?;
    let to = file.to_str().ok_or("文件名不受支持")?;
    store.database.execute("VACUUM INTO ?1", [to])?;
    let mut database = Connection::open(file)?;
    // What is deleted here would still be in the file otherwise.
    database.execute_batch("PRAGMA journal_mode = DELETE; PRAGMA secure_delete = ON;")?;
    let transaction = database.transaction()?;
    // Settings belong to the computer.
    transaction.execute_batch(
        "DELETE FROM setting;
         DELETE FROM site;
         CREATE TABLE backup (
             version INTEGER NOT NULL, salt BLOB NOT NULL, rounds INTEGER NOT NULL, key BLOB NOT NULL
         );",
    )?;
    transaction.execute(
        "INSERT INTO backup (version, salt, rounds, key) VALUES (?1, ?2, ?3, ?4)",
        params![VERSION, salt.as_slice(), ROUNDS as i64, wrapped],
    )?;
    Ok(transaction.commit()?)
}

/// Opens a backup, in which nothing can be changed.
pub fn open(file: &Path, password: &str) -> Result<Store> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let database = Connection::open_with_flags(file, flags)?;
    // It may come from anywhere, and is only read.
    let row = database
        .execute_batch("PRAGMA trusted_schema = OFF; PRAGMA cache_size = -1024;")
        .and_then(|()| {
            let sql = "SELECT version, salt, rounds, key FROM backup";
            database.query_row(sql, [], |row| {
                let (salt, key): (Vec<u8>, Vec<u8>) = (row.get(1)?, row.get(3)?);
                Ok((row.get::<_, i64>(0)?, salt, row.get::<_, i64>(2)?, key))
            })
        });
    let (version, salt, rounds, wrapped) = row.map_err(|_| WRONG_FILE)?;
    if version > VERSION {
        return Err("这个备份来自更新的版本，请先更新 Xuan".into());
    }
    let rounds = u64::try_from(rounds).ok();
    let rounds = rounds.filter(|rounds| (1..=MOST_ROUNDS).contains(rounds));
    let with = Key::from_password(password, &salt, rounds.ok_or(WRONG_FILE)?)?;
    Ok(Store {
        directory: file.to_owned(),
        database,
        key: Key::unwrap(&wrapped, &with).map_err(|_| WRONG_PASSWORD)?,
    })
}

/// Adds everything that is in a backup to the history, with its time, star, pin, groups and tags.
/// What is there already stays and gets these as well, so doing it twice changes nothing. Other
/// processes can use the history meanwhile. `progress` gets the part that is done.
pub fn restore(
    backup: &Store,
    store: &mut Store,
    mut progress: impl FnMut(f32),
) -> Result<Restored> {
    // Pictures are decoded to tell whether they are there.
    win::initialize_com();
    let is_same_key = backup.key.is_same(&store.key);
    let mut sources = HashMap::new();
    let icons = store.sources()?;
    for (id, path, name, icon) in
        read_all(backup, "SELECT id, path, name, icon FROM source", |row| {
            let icon: Option<Vec<u8>> = row.get(3)?;
            let id: i64 = row.get(0)?;
            Ok((id, backup.text(row, 1), backup.text(row, 2), icon))
        })?
    {
        // The entry is worth more than where it is from.
        let (Ok(path), Ok(name)) = (path, name) else {
            continue;
        };
        let new = store.source_id(Path::new(&path), &name)?;
        let has_icon = icons.get(&new).is_some_and(|known| known.icon.is_some());
        if let Some(icon) = icon.filter(|_| !has_icon) {
            store.set_source_icon(new, &icon)?;
        }
        sources.insert(id, new);
    }
    let named = |sql: &str| -> Result<Vec<(i64, String, i64)>> {
        read_all(backup, sql, |row| {
            let name = backup.text(row, 1).unwrap_or_else(|_| NAMELESS.to_owned());
            Ok((row.get(0)?, name, row.get(2)?))
        })
    };
    // Several groups can have the same name. Each of them has its own counterpart.
    let mut groups = HashMap::new();
    let mut known = store.groups()?;
    for (id, name, _) in named("SELECT id, name, position FROM category ORDER BY position, id")? {
        let new = match known.iter().position(|known| known.name == name) {
            Some(place) => known.remove(place).id,
            None => store.add_group(&name)?,
        };
        groups.insert(id, new);
    }
    let mut tags = HashMap::new();
    for (id, name, hue) in named("SELECT id, name, hue FROM tag ORDER BY id")? {
        let count = store.tags()?.len();
        let new = store.add_tag(&name)?;
        if let Some(hue) = Hue::ALL.get(hue as usize)
            && store.tags()?.len() > count
        {
            store.set_hue(new, *hue)?;
        }
        tags.insert(id, new);
    }
    let map = |ids: &[i64], new: &HashMap<i64, i64>| -> Vec<i64> {
        ids.iter().filter_map(|id| new.get(id).copied()).collect()
    };

    let mut restored = Restored::default();
    let mut entries = Vec::new();
    backup.visit_entries(|entry| {
        match entry {
            Ok(entry) => entries.push(entry),
            Err(_) => restored.damaged += 1,
        }
        Ok(())
    })?;
    for (index, entry) in entries.iter().enumerate() {
        progress(index as f32 / entries.len() as f32);
        let entry = Entry {
            source: entry
                .source
                .and_then(|source| sources.get(&source).copied()),
            groups: map(&entry.groups, &groups),
            tags: map(&entry.tags, &tags),
            ..entry.clone()
        };
        let Ok(Some(old)) = backup.fingerprint(entry.id) else {
            restored.damaged += 1;
            continue;
        };
        if is_same_key && mark_known(store, &entry, &old, pin_time(backup, entry.id)?)? {
            restored.known += 1;
            continue;
        }
        let Ok(payloads) = payloads_of(backup, entry.id) else {
            restored.damaged += 1;
            continue;
        };
        let hash = if is_same_key {
            old
        } else {
            // A picture that cannot be decoded any more is still worth having.
            Content::stored_fingerprint(&payloads, &store.key)
                .or_else(|_| store.key.fingerprint(&[&old, b"restored"]))?
        };
        let pinned = pin_time(backup, entry.id)?;
        if mark_known(store, &entry, &hash, pinned)? {
            restored.known += 1;
            continue;
        }
        add(store, &entry, &hash, &payloads, pinned)?;
        restored.added += 1;
    }
    progress(1.0);
    Ok(restored)
}

fn read_all<T>(
    store: &Store,
    sql: &str,
    mut read: impl FnMut(&Row) -> Result<T>,
) -> Result<Vec<T>> {
    let mut statement = store.database.prepare(sql)?;
    let mut rows = statement.query([])?;
    let mut all = Vec::new();
    while let Some(row) = rows.next()? {
        all.push(read(row)?);
    }
    Ok(all)
}

fn pin_time(store: &Store, entry: i64) -> Result<Option<i64>> {
    let sql = "SELECT time FROM pin WHERE entry = ?1";
    let mut statement = store.database.prepare_cached(sql)?;
    Ok(statement.query_row([entry], |row| row.get(0)).optional()?)
}

fn payloads_of(store: &Store, entry: i64) -> Result<Vec<(Format, Vec<u8>)>> {
    let mut payloads = Vec::new();
    for format in Format::ALL {
        if let Some(data) = store.payload(entry, format)? {
            payloads.push((format, data));
        }
    }
    if payloads.is_empty() {
        return Err(super::DAMAGED.into());
    }
    Ok(payloads)
}

/// Gives the entry with this content the marks of the one in the backup, if there is one.
fn mark_known(store: &mut Store, entry: &Entry, hash: &[u8], pinned: Option<i64>) -> Result<bool> {
    let transaction = store.database.transaction()?;
    let id: Option<i64> = transaction
        .query_row(
            "UPDATE entry SET favorite = max(favorite, ?2), time = max(time, ?3) WHERE hash = ?1
             RETURNING id",
            params![hash, entry.favorite, entry.time],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(id) = id {
        mark(&transaction, id, entry, pinned)?;
    }
    transaction.commit()?;
    Ok(id.is_some())
}

fn add(
    store: &mut Store,
    entry: &Entry,
    hash: &[u8],
    payloads: &[(Format, Vec<u8>)],
    pinned: Option<i64>,
) -> Result<()> {
    let preview = store.key.encrypt(entry.preview.as_bytes())?;
    let transaction = store.database.transaction()?;
    let id: Option<i64> = transaction
        .query_row(
            "INSERT INTO entry
                 (kind, hash, time, source, favorite, size, length, width, height, rich, preview)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?7, ?8, 0, ?9)
             ON CONFLICT (hash) DO NOTHING RETURNING id",
            params![
                entry.kind as i64,
                hash,
                entry.time,
                entry.source,
                entry.favorite,
                entry.length as i64,
                entry.width,
                entry.height,
                preview
            ],
            |row| row.get(0),
        )
        .optional()?;
    // The same may have been copied in this moment.
    let Some(id) = id else {
        drop(transaction);
        return mark_known(store, entry, hash, pinned).map(|_| ());
    };
    for (format, data) in payloads {
        write_payload(&transaction, &store.key, id, *format, data)?;
    }
    count_formats(&transaction, id)?;
    mark(&transaction, id, entry, pinned)?;
    Ok(transaction.commit()?)
}

fn mark(database: &Connection, id: i64, entry: &Entry, pinned: Option<i64>) -> Result<()> {
    // Groups and tags can be deleted in the panel, but the numbers are never used again.
    for (sql, others) in [
        (
            "INSERT OR IGNORE INTO member (category, entry)
             SELECT id, ?2 FROM category WHERE id = ?1",
            &entry.groups,
        ),
        (
            "INSERT OR IGNORE INTO tagged (tag, entry) SELECT id, ?2 FROM tag WHERE id = ?1",
            &entry.tags,
        ),
    ] {
        for other in others {
            database.execute(sql, [*other, id])?;
        }
    }
    if let Some(time) = pinned {
        let sql = "INSERT OR IGNORE INTO pin (entry, time) VALUES (?1, ?2)";
        database.execute(sql, [id, time])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::picture_from_pixels;
    use crate::image::Pixels;
    use crate::store::{Hue, Limit, NewEntry};
    use crate::win::test_dir;

    const LIMIT: Limit = Limit {
        count: 500,
        bytes: 1 << 30,
    };
    const PASSWORD: &str = "正确的密码 123";

    fn text(store: &Store, text: &str) -> NewEntry {
        let content = Content {
            text: Some(text.to_owned()),
            html: Some(format!("<b>{text}</b>").into_bytes()),
            ..Default::default()
        };
        content.into_entry(store.key()).unwrap().unwrap()
    }

    fn picture(store: &Store) -> NewEntry {
        let pixels = Pixels {
            width: 3,
            height: 2,
            data: (0..24).map(|index| (index * 10) | 3).collect(),
        };
        picture_from_pixels(pixels, store.key()).unwrap()
    }

    fn history(name: &str) -> Store {
        Store::open(&test_dir(name)).unwrap()
    }

    /// What the user knows of an entry.
    fn describe(store: &Store) -> Vec<String> {
        let groups: HashMap<_, _> = store
            .groups()
            .unwrap()
            .into_iter()
            .map(|it| (it.id, it.name))
            .collect();
        let tags: HashMap<_, _> = store
            .tags()
            .unwrap()
            .into_iter()
            .map(|it| (it.id, (it.name, it.hue)))
            .collect();
        let sources = store.sources().unwrap();
        let entries = store.entries().unwrap().into_iter();
        let describe = |entry: Entry| {
            let payloads = payloads_of(store, entry.id).unwrap();
            let groups: Vec<_> = entry.groups.iter().map(|id| &groups[id]).collect();
            let tags: Vec<_> = entry.tags.iter().map(|id| &tags[id]).collect();
            let source = entry
                .source
                .map(|id| (&sources[&id].name, &sources[&id].icon));
            let Entry {
                kind,
                time,
                favorite,
                pinned,
                length,
                width,
                height,
                rich,
                preview,
                ..
            } = &entry;
            format!(
                "{kind:?} {time} {favorite} {pinned} {length} {width} {height} {rich} {preview} {groups:?} {tags:?} {source:?} {payloads:?}"
            )
        };
        entries.map(describe).collect()
    }

    fn full_history(name: &str) -> Store {
        win::initialize_com();
        let mut store = history(name);
        let source = Some((Path::new("C:\\word.exe"), "Word"));
        let first = text(&store, "第一");
        let first = store.add(&first, source, 1000, LIMIT).unwrap().unwrap();
        let long = text(&store, &"长".repeat(500_000));
        store.add(&long, None, 2000, LIMIT).unwrap();
        let image = picture(&store);
        let image = store.add(&image, source, 3000, LIMIT).unwrap().unwrap();
        let files = Content {
            files: vec!["C:\\a.txt".into(), "C:\\文件.txt".into()],
            ..Default::default()
        };
        let files = files.into_entry(store.key()).unwrap().unwrap();
        store.add(&files, None, 4000, LIMIT).unwrap();
        store.set_favorite(first, true).unwrap();
        store.set_pinned(image, true, 5000).unwrap();
        store.set_source_icon(1, b"icon").unwrap();
        let group = store.add_group("发票").unwrap();
        store.set_member(group, first, true).unwrap();
        let tag = store.add_tag("工作").unwrap();
        store.set_hue(tag, Hue::Mauve).unwrap();
        store.set_tagged(tag, image, true).unwrap();
        store.set_setting("max_count", "800").unwrap();
        store.set_setting("excluded", "C:\\secret.exe").unwrap();
        store
    }

    #[test]
    fn everything_comes_back_on_a_computer_with_another_key() {
        let store = full_history("backup-from");
        let file = test_dir("backup-file").join("历史.xuan");
        write(&store, &file, PASSWORD).unwrap();
        let backup = open(&file, PASSWORD).unwrap();
        for name in ["max_count", "excluded"] {
            assert_eq!(backup.setting(name).unwrap(), None);
        }

        let mut other = history("backup-to");
        let mut parts = Vec::new();
        let restored = restore(&backup, &mut other, |part| parts.push(part)).unwrap();
        assert_eq!(
            (restored.added, restored.known, restored.damaged),
            (4, 0, 0)
        );
        assert_eq!(describe(&other), describe(&store));
        assert_eq!(other.usage().unwrap(), store.usage().unwrap());
        assert!(parts.is_sorted() && parts.last() == Some(&1.0));

        // Again, nothing changes.
        let restored = restore(&backup, &mut other, |_| ()).unwrap();
        assert_eq!((restored.added, restored.known), (0, 4));
        assert_eq!(describe(&other), describe(&store));
        // Copying the same again is the same entry.
        for entry in [text(&other, "第一"), picture(&other)] {
            other.add(&entry, None, 9000, LIMIT).unwrap();
        }
        assert_eq!(other.entries().unwrap().len(), 4);
    }

    #[test]
    fn restoring_adds_to_what_is_there_and_takes_nothing_away() {
        let store = full_history("backup-merge-from");
        let file = test_dir("backup-merge-file").join("a.xuan");
        write(&store, &file, PASSWORD).unwrap();
        let backup = open(&file, PASSWORD).unwrap();

        let mut other = history("backup-merge-to");
        let known = text(&other, "第一");
        let known = other.add(&known, None, 7000, LIMIT).unwrap().unwrap();
        let new = text(&other, "新的");
        other.add(&new, None, 8000, LIMIT).unwrap();
        let group = other.add_group("发票").unwrap();
        let tag = other.add_tag("工作").unwrap();
        let hue = other.tags().unwrap()[0].hue;
        let restored = restore(&backup, &mut other, |_| ()).unwrap();
        assert_eq!((restored.added, restored.known), (3, 1));
        let entries = other.entries().unwrap();
        assert_eq!(entries.len(), 5);
        let first = entries.iter().find(|entry| entry.id == known).unwrap();
        // It was copied later here, but has the marks of both.
        assert!(first.favorite && first.time == 7000);
        assert_eq!(first.groups, [group]);
        assert_eq!(
            (other.groups().unwrap().len(), other.tags().unwrap().len()),
            (1, 1)
        );
        assert_eq!(
            (other.tags().unwrap()[0].id, other.tags().unwrap()[0].hue),
            (tag, hue)
        );
    }

    #[test]
    fn deleted_entries_come_back_into_the_same_history() {
        let mut store = full_history("backup-same");
        let file = test_dir("backup-same-file").join("a.xuan");
        let before = describe(&store);
        write(&store, &file, PASSWORD).unwrap();
        // A second one takes the place of the first.
        write(&store, &file, PASSWORD).unwrap();
        let ids: Vec<i64> = store.entries().unwrap().iter().map(|it| it.id).collect();
        store.delete(&ids[..2]).unwrap();
        let backup = open(&file, PASSWORD).unwrap();
        let restored = restore(&backup, &mut store, |_| ()).unwrap();
        assert_eq!((restored.added, restored.known), (2, 2));
        assert_eq!(describe(&store), before);
    }

    #[test]
    fn a_backup_tells_nothing_without_its_password() {
        let store = full_history("backup-secret");
        let folder = test_dir("backup-secret-file");
        let file = folder.join("a.xuan");
        write(&store, &file, PASSWORD).unwrap();
        let error = |password: &str| open(&file, password).err().unwrap().to_string();
        assert_eq!(error("错误的密码 123"), WRONG_PASSWORD);
        assert_eq!(error(""), WRONG_PASSWORD);
        let raw = std::fs::read(&file).unwrap();
        for needle in ["第一", "word.exe", "发票", "工作", "secret.exe", PASSWORD] {
            let mut parts = raw.windows(needle.len());
            assert!(!parts.any(|part| part == needle.as_bytes()), "{needle}");
        }
        let names: Vec<_> = std::fs::read_dir(&folder).unwrap().collect();
        assert_eq!(names.len(), 1, "nothing else is left there");
    }

    #[test]
    fn other_files_are_not_backups() {
        let folder = test_dir("backup-wrong");
        let file = folder.join("a.xuan");
        std::fs::write(&file, "text".repeat(2000)).unwrap();
        let error = |file: &Path| open(file, PASSWORD).err().unwrap().to_string();
        assert_eq!(error(&file), WRONG_FILE);
        let store = history("backup-wrong-history");
        assert_eq!(error(&store.directory().join("history.db")), WRONG_FILE);
        assert!(open(&folder.join("missing.xuan"), PASSWORD).is_err());
        assert!(!folder.join("missing.xuan").exists());
        // What cannot be written leaves nothing behind, and what was there stays.
        assert!(write(&store, &folder.join("missing").join("a.xuan"), PASSWORD).is_err());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
    }

    #[test]
    fn an_entry_that_is_damaged_does_not_keep_the_others_back() {
        let store = full_history("backup-damaged");
        let file = test_dir("backup-damaged-file").join("a.xuan");
        write(&store, &file, PASSWORD).unwrap();
        let database = Connection::open(&file).unwrap();
        let sql = "UPDATE payload SET data = zeroblob(100) WHERE entry = 1 AND format = 0";
        assert_eq!(database.execute(sql, []).unwrap(), 1);
        drop(database);
        let backup = open(&file, PASSWORD).unwrap();
        let mut other = history("backup-damaged-to");
        let restored = restore(&backup, &mut other, |_| ()).unwrap();
        assert_eq!((restored.added, restored.damaged), (3, 1));
    }

    #[test]
    fn what_cannot_be_read_does_not_keep_the_rest_back() {
        let store = full_history("backup-unread");
        let file = test_dir("backup-unread-file").join("a.xuan");
        write(&store, &file, PASSWORD).unwrap();
        let database = Connection::open(&file).unwrap();
        for sql in [
            "UPDATE entry SET preview = zeroblob(100) WHERE id = 2",
            "UPDATE source SET name = zeroblob(100)",
            "UPDATE category SET name = zeroblob(100)",
            "UPDATE tag SET name = zeroblob(100)",
        ] {
            assert_eq!(database.execute(sql, []).unwrap(), 1, "{sql}");
        }
        drop(database);
        let backup = open(&file, PASSWORD).unwrap();
        let mut other = history("backup-unread-to");
        let restored = restore(&backup, &mut other, |_| ()).unwrap();
        assert_eq!((restored.added, restored.damaged), (3, 1));
        let groups = other.groups().unwrap();
        assert_eq!((groups.len(), &*groups[0].name), (1, NAMELESS));
        let entries = other.entries().unwrap();
        assert_eq!(entries.iter().filter(|it| !it.groups.is_empty()).count(), 1);
    }

    #[test]
    fn groups_with_the_same_name_stay_apart() {
        let mut store = full_history("backup-groups");
        let second = store.add_group("发票").unwrap();
        let new = text(&store, "第二");
        let new = store.add(&new, None, 6000, LIMIT).unwrap().unwrap();
        store.set_member(second, new, true).unwrap();
        let file = test_dir("backup-groups-file").join("a.xuan");
        write(&store, &file, PASSWORD).unwrap();
        let backup = open(&file, PASSWORD).unwrap();
        let before = describe(&store);
        restore(&backup, &mut store, |_| ()).unwrap();
        assert_eq!(describe(&store), before);
        assert_eq!(store.groups().unwrap().len(), 2);
        let mut other = history("backup-groups-to");
        for _ in 0..2 {
            restore(&backup, &mut other, |_| ()).unwrap();
            let entries = other.entries().unwrap();
            let grouped = entries.iter().filter(|entry| !entry.groups.is_empty());
            let groups: Vec<_> = grouped.map(|entry| entry.groups.clone()).collect();
            assert!(groups.len() == 2 && groups[0] != groups[1], "{groups:?}");
            assert_eq!(other.groups().unwrap().len(), 2);
        }
    }
}
