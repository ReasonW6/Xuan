//! The encrypted history database.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

pub mod backup;

use crate::crypt::{FOREIGN, Fingerprint, Key, OVERHEAD};
use crate::win::{Result, now_ms};

const DATABASE: &str = "history.db";
const KEY: &str = "key";
const FILES: [&str; 4] = [DATABASE, "history.db-wal", "history.db-shm", KEY];
/// What the folders of histories that were set aside begin with.
const UNREADABLE: &str = "unreadable-";
/// Characters of text kept with each entry for the list; longer text is read on demand.
pub const PREVIEW_LENGTH: usize = 400;
/// Longer data is encrypted and stored in parts of this length, so that it never has to be in
/// memory as a whole more than once, and its beginning can be read without the rest.
const PART: usize = 1 << 20;
const DAMAGED: &str = "历史中的数据不完整";
/// Takes the place of a name that cannot be read.
const NAMELESS: &str = "名称已损坏";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS setting (name TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS source (
    id INTEGER PRIMARY KEY, hash BLOB NOT NULL UNIQUE, path BLOB NOT NULL, name BLOB NOT NULL, icon BLOB
);
CREATE TABLE IF NOT EXISTS entry (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind INTEGER NOT NULL,
    hash BLOB NOT NULL UNIQUE,
    time INTEGER NOT NULL,
    source INTEGER REFERENCES source(id),
    favorite INTEGER NOT NULL DEFAULT 0,
    size INTEGER NOT NULL,
    length INTEGER NOT NULL,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    rich INTEGER NOT NULL,
    preview BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS entry_time ON entry(time);
CREATE TABLE IF NOT EXISTS payload (
    entry INTEGER NOT NULL REFERENCES entry(id) ON DELETE CASCADE,
    format INTEGER NOT NULL,
    data BLOB NOT NULL,
    PRIMARY KEY (entry, format)
);
CREATE TABLE IF NOT EXISTS part (
    entry INTEGER NOT NULL,
    format INTEGER NOT NULL,
    position INTEGER NOT NULL,
    data BLOB NOT NULL,
    PRIMARY KEY (entry, format, position),
    FOREIGN KEY (entry, format) REFERENCES payload(entry, format) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS category (
    id INTEGER PRIMARY KEY AUTOINCREMENT, name BLOB NOT NULL, position INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS member (
    category INTEGER NOT NULL REFERENCES category(id) ON DELETE CASCADE,
    entry INTEGER NOT NULL REFERENCES entry(id) ON DELETE CASCADE,
    PRIMARY KEY (category, entry)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS member_entry ON member(entry);
CREATE TABLE IF NOT EXISTS tag (
    id INTEGER PRIMARY KEY AUTOINCREMENT, name BLOB NOT NULL, hue INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS tagged (
    tag INTEGER NOT NULL REFERENCES tag(id) ON DELETE CASCADE,
    entry INTEGER NOT NULL REFERENCES entry(id) ON DELETE CASCADE,
    PRIMARY KEY (tag, entry)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS tagged_entry ON tagged(entry);
CREATE TABLE IF NOT EXISTS pin (
    entry INTEGER PRIMARY KEY REFERENCES entry(id) ON DELETE CASCADE, time INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS site (
    hash BLOB PRIMARY KEY, icon BLOB, due INTEGER NOT NULL
);
";

/// Entries the history limit applies to: neither favorites nor pinned nor in any group. Tags are
/// only for finding them again.
const TEMPORARY: &str = "favorite = 0 AND id NOT IN (SELECT entry FROM member)
    AND id NOT IN (SELECT entry FROM pin)";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text = 0,
    Image = 1,
    Files = 2,
    Link = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Text = 0,
    Html = 1,
    Rtf = 2,
    Png = 3,
    Files = 4,
    /// Small version of an image for the list.
    Thumbnail = 5,
    /// A picture that was copied as a file, for when that file is gone.
    Original = 6,
    /// Tells whether the file of a [`Png`](Self::Png) was changed since it was copied.
    Stamp = 7,
}

impl Format {
    pub const ALL: [Self; 8] = [
        Self::Text,
        Self::Html,
        Self::Rtf,
        Self::Png,
        Self::Files,
        Self::Thumbnail,
        Self::Original,
        Self::Stamp,
    ];
}

/// Something that was copied, ready to be recorded.
pub struct NewEntry {
    pub kind: Kind,
    /// Decides which copies count as the same content.
    pub fingerprint: Fingerprint,
    pub preview: String,
    /// Characters of text or number of files.
    pub length: usize,
    /// Zero for everything without a picture, and for files until their picture was read.
    pub width: u32,
    pub height: u32,
    pub payloads: Vec<(Format, Vec<u8>)>,
    /// Formats that are not here because an earlier copy of the same content has them already.
    pub known: Vec<Format>,
    /// Formats that follow with [`Store::attach`]. Until then those of an earlier copy stay.
    pub later: Vec<Format>,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub id: i64,
    pub kind: Kind,
    pub time: i64,
    pub source: Option<i64>,
    pub favorite: bool,
    /// Stays above all entries that are not.
    pub pinned: bool,
    pub length: usize,
    pub width: u32,
    pub height: u32,
    pub rich: bool,
    /// How much space all its formats take.
    pub size: i64,
    /// Beginning of the text, or the file paths separated by line breaks. Pictures that were
    /// copied as a file as well have its path here.
    pub preview: String,
    pub groups: Vec<i64>,
    /// The oldest tag first.
    pub tags: Vec<i64>,
}

#[derive(Clone, Debug)]
pub struct Source {
    pub path: PathBuf,
    pub name: String,
    pub icon: Option<Vec<u8>>,
}

#[derive(Clone, Debug)]
pub struct Group {
    pub id: i64,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct Tag {
    pub id: i64,
    /// Without the sign that is shown before it.
    pub name: String,
    pub hue: Hue,
}

/// The color of a tag, which looks different in the light and in the dark. New tags get them in
/// this order, in which neighbors are easy to tell apart. The numbers are in the database.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Hue {
    Sage = 0,
    Apricot = 1,
    Lavender = 2,
    Teal = 3,
    Rose = 4,
    Sky = 5,
    Sand = 6,
    Mauve = 7,
}

impl Hue {
    pub const ALL: [Self; 8] = [
        Self::Sage,
        Self::Apricot,
        Self::Lavender,
        Self::Teal,
        Self::Rose,
        Self::Sky,
        Self::Sand,
        Self::Mauve,
    ];

    /// The one that the fewest of these tags have, for another one.
    pub fn for_new(tags: &[Tag]) -> Self {
        let count = |hue: &Self| tags.iter().filter(|tag| tag.hue == *hue).count();
        let rarest = Self::ALL.into_iter().min_by_key(count);
        rarest.unwrap_or(Self::Sage)
    }

    /// The one that is so many places further on in the row of all.
    pub fn neighbor(self, distance: isize) -> Self {
        let count = Self::ALL.len() as isize;
        Self::ALL[(self as isize + distance).rem_euclid(count) as usize]
    }
}

/// What is known about the icon of a site.
#[derive(Clone, Debug, PartialEq)]
pub struct SiteIcon {
    /// `None` if there is none.
    pub file: Option<Vec<u8>>,
    /// When to ask the site again.
    pub due: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    pub count: i64,
    pub bytes: i64,
    pub kept_count: i64,
    pub kept_bytes: i64,
}

#[derive(Clone, Copy)]
pub struct Limit {
    pub count: i64,
    pub bytes: i64,
}

pub struct Store {
    directory: PathBuf,
    database: Connection,
    key: Key,
}

impl Store {
    pub fn open(directory: &Path) -> Result<Self> {
        let key = Self::key_of(directory)?;
        let mut database = Connection::open(directory.join(DATABASE))?;
        database.busy_timeout(Duration::from_secs(5))?;
        // One that reads first and writes then fails at once if the other process is writing, and
        // a copy would be lost. This way it waits before it reads.
        database.set_transaction_behavior(TransactionBehavior::Immediate);
        // Setting this writes to the database, even if nothing changes, and so would wait until the
        // other process has written.
        const INCREMENTAL: i64 = 2;
        let vacuum = database.pragma_query_value(None, "auto_vacuum", |row| row.get(0));
        if vacuum != Ok(INCREMENTAL) {
            database.pragma_update(None, "auto_vacuum", INCREMENTAL)?;
        }
        database.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;
             PRAGMA cache_size = -1024;",
        )?;
        database.execute_batch(SCHEMA)?;
        Ok(Self {
            directory: directory.to_owned(),
            database,
            key,
        })
    }

    /// The key of the history in `directory`, which other threads can use as well.
    pub fn key_of(directory: &Path) -> Result<Key> {
        std::fs::create_dir_all(directory)?;
        let path = directory.join(KEY);
        // A new key would be of no use for what is there already.
        if exists(directory) && !path.try_exists()? {
            set_aside(directory)?;
        }
        match Key::load_or_create(&path) {
            Err(error) if error.to_string() == FOREIGN => {
                // Another account or a reinstalled Windows: keep the unreadable history, start over.
                set_aside(directory)?;
                Key::load_or_create(&path)
            }
            // Anything else may pass, and then the history can be read again.
            key => key,
        }
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn key(&self) -> &Key {
        &self.key
    }

    /// Records a copy. Known content moves to the front with its new source and formats.
    /// Returns `None` if the content alone would exceed the space limit, or if the history does
    /// not have the formats that should be `known`.
    pub fn add(
        &mut self,
        entry: &NewEntry,
        source: Option<(&Path, &str)>,
        now: i64,
        limit: Limit,
    ) -> Result<Option<i64>> {
        let size = space_of(entry);
        if size > limit.bytes {
            return Ok(None);
        }
        let preview = self.key.encrypt(entry.preview.as_bytes())?;
        let source = source
            .map(|(path, name)| self.source_id(path, name))
            .transpose()?;

        let transaction = self.database.transaction()?;
        // The panel may have deleted the entry meanwhile.
        if !entry.known.is_empty() && !has_formats(&transaction, entry)? {
            return Ok(None);
        }
        // Clock changes must not push a new copy behind older ones.
        let latest: Option<i64> =
            transaction.query_row("SELECT max(time) FROM entry", [], |row| row.get(0))?;
        let time = now.max(latest.map_or(now, |latest| latest + 1));
        let id: i64 = transaction.query_row(
            "INSERT INTO entry (kind, hash, time, source, size, length, width, height, rich, preview)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT (hash) DO UPDATE SET kind = ?1, time = ?3, source = ?4, size = ?5,
                 length = ?6, width = ?7, height = ?8, rich = ?9, preview = ?10
             RETURNING id",
            params![
                entry.kind as i64,
                entry.fingerprint.as_slice(),
                time,
                source,
                size,
                entry.length as i64,
                entry.width,
                entry.height,
                is_rich(entry),
                preview
            ],
            |row| row.get(0),
        )?;
        // The same content has the same text.
        let kept = [&entry.known[..], &entry.later, &[Format::Text]].concat();
        write_payloads(&transaction, &self.key, id, entry, &kept)?;
        if !(entry.known.is_empty() && entry.later.is_empty()) {
            count_formats(&transaction, id)?;
        }
        transaction.commit()?;
        self.enforce(limit)?;
        Ok(Some(id))
    }

    /// Adds a format that was read later than the rest of a copy. Nothing happens if the entry has
    /// other content now, or if there is no room for that much.
    pub fn attach(
        &mut self,
        (id, fingerprint): (i64, &Fingerprint),
        (format, data): (Format, &[u8]),
        limit: Limit,
    ) -> Result<()> {
        let transaction = self.database.transaction()?;
        let size: Option<i64> = transaction
            .query_row(
                "SELECT size FROM entry WHERE id = ?1 AND hash = ?2",
                params![id, fingerprint.as_slice()],
                |row| row.get(0),
            )
            .optional()?;
        if size.is_none_or(|size| size + space(data) > limit.bytes) {
            return Ok(());
        }
        write_payload(&transaction, &self.key, id, format, data)?;
        count_formats(&transaction, id)?;
        transaction.commit()?;
        self.enforce_but_keep(Some(id), limit)
    }

    /// Gives an entry new content. It keeps its place, source, star, pin, groups and tags. If
    /// another entry already has this content, both become one. Returns `false` if the entry is
    /// gone.
    pub fn replace(&mut self, id: i64, entry: &NewEntry, limit: Limit) -> Result<bool> {
        if space_of(entry) > limit.bytes {
            return Err("内容超过了历史的占用上限".into());
        }
        let transaction = self.database.transaction()?;
        let same: Option<i64> = transaction
            .query_row(
                "SELECT id FROM entry WHERE hash = ?1 AND id <> ?2",
                params![entry.fingerprint.as_slice(), id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(same) = same {
            merge(&transaction, same, id)?;
        }
        if !update(&transaction, &self.key, id, entry)? {
            return Ok(false);
        }
        transaction.commit()?;
        self.enforce_but_keep(Some(id), limit)?;
        Ok(true)
    }

    /// Adds the picture to an entry that was only a file so far. If the history has this picture
    /// already, both become one, which keeps the id of the picture and the content of the later
    /// copy. The file is kept in any case. Returns the entry with the picture, or `None` if the
    /// file entry is gone or was changed or copied again since `time`.
    pub fn complete(
        &mut self,
        (id, time): (i64, i64),
        entry: &NewEntry,
        limit: Limit,
    ) -> Result<Option<i64>> {
        let sql =
            format!("SELECT {TEMPORARY} FROM entry WHERE id = ?1 AND kind = ?2 AND time = ?3");
        let file = params![id, Kind::Files as i64, time];
        let is_temporary: Option<bool> = self
            .database
            .query_row(&sql, file, |row| row.get(0))
            .optional()?;
        let Some(is_temporary) = is_temporary else {
            return Ok(None);
        };
        // Looking at an entry is no reason to delete others.
        if is_temporary && self.usage()?.bytes + space_of(entry) > limit.bytes {
            let mut payloads = entry.payloads.iter();
            if let Some((_, file)) = payloads.find(|(format, _)| *format == Format::Thumbnail) {
                self.set_thumbnail((id, time), (entry.width, entry.height), file)?;
            }
            return Ok(Some(id));
        }
        // From now on, the background process cannot record another copy in between.
        let transaction = self.database.transaction()?;
        if !transaction.prepare(&sql)?.exists(file)? {
            return Ok(None);
        }
        // The entry with the same picture, whether it is older, and whether it knows its file.
        let same: Option<(i64, bool, bool)> = transaction
            .query_row(
                "SELECT id, time < (SELECT time FROM entry WHERE id = ?2),
                     EXISTS (SELECT 1 FROM payload WHERE payload.entry = entry.id AND format = ?3)
                 FROM entry WHERE hash = ?1 AND id <> ?2",
                params![entry.fingerprint.as_slice(), id, Format::Files as i64],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let kept = same.map_or(id, |(same, ..)| same);
        if let Some((same, is_older, has_file)) = same {
            if is_older {
                transaction.execute(
                    "UPDATE entry SET source = (SELECT source FROM entry WHERE id = ?1)
                     WHERE id = ?2",
                    [id, same],
                )?;
            }
            merge(&transaction, id, same)?;
            if is_older || !has_file {
                update(&transaction, &self.key, same, entry)?;
            }
        } else {
            update(&transaction, &self.key, id, entry)?;
        }
        transaction.commit()?;
        Ok(Some(kept))
    }

    /// Keeps what a picture file looks like that was copied at `time`. Copying it again forgets it.
    pub fn set_thumbnail(
        &mut self,
        (id, time): (i64, i64),
        (width, height): (u32, u32),
        file: &[u8],
    ) -> Result<()> {
        let transaction = self.database.transaction()?;
        let changed = transaction.execute(
            "UPDATE entry SET width = ?2, height = ?3, size = size + ?4
             WHERE id = ?1 AND kind = ?5 AND width = 0 AND time = ?6",
            params![id, width, height, space(file), Kind::Files as i64, time],
        )?;
        if changed > 0 {
            write_payload(&transaction, &self.key, id, Format::Thumbnail, file)?;
        }
        Ok(transaction.commit()?)
    }

    /// Deletes the oldest temporary entries until both limits hold.
    pub fn enforce(&mut self, limit: Limit) -> Result<()> {
        self.enforce_but_keep(None, limit)
    }

    /// An entry that was just changed may be the oldest one, but must not vanish because of that.
    fn enforce_but_keep(&mut self, changed: Option<i64>, limit: Limit) -> Result<()> {
        // The other process may copy one of them again, which must not happen after this looked.
        let transaction = self.database.transaction()?;
        let mut doomed = Vec::new();
        {
            let sql = format!(
                "SELECT id, size FROM entry WHERE {TEMPORARY} ORDER BY id IS ?1 DESC, time DESC"
            );
            let mut statement = transaction.prepare(&sql)?;
            let mut rows = statement.query([changed])?;
            let (mut count, mut bytes, mut full) = (0, 0, false);
            while let Some(row) = rows.next()? {
                count += 1;
                bytes += row.get::<_, i64>(1)?;
                full |= count > limit.count || bytes > limit.bytes;
                if full {
                    doomed.push(row.get::<_, i64>(0)?);
                }
            }
        }
        if doomed.is_empty() {
            return Ok(());
        }
        for id in doomed {
            transaction.execute("DELETE FROM entry WHERE id = ?1", [id])?;
        }
        transaction.commit()?;
        self.release_space()
    }

    #[cfg(test)]
    pub fn delete(&mut self, entries: &[i64]) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let transaction = self.database.transaction()?;
        for id in entries {
            transaction.execute("DELETE FROM entry WHERE id = ?1", [id])?;
        }
        transaction.commit()?;
        self.release_space()
    }

    /// Deletes entries that still are from the time given with them. Others were copied again.
    pub fn delete_unless_copied(&mut self, entries: &[(i64, i64)]) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let transaction = self.database.transaction()?;
        for (id, time) in entries {
            transaction.execute("DELETE FROM entry WHERE id = ?1 AND time = ?2", [id, time])?;
        }
        transaction.commit()?;
        // They are gone, even if the file can only get smaller later.
        let _ = self.release_space();
        Ok(())
    }

    /// Deletes everything except favorites, pinned and grouped entries. The icons of sites would
    /// still tell something about what was there.
    pub fn clear(&mut self) -> Result<()> {
        self.database
            .execute(&format!("DELETE FROM entry WHERE {TEMPORARY}"), [])?;
        self.clear_site_icons()
    }

    fn release_space(&self) -> Result<()> {
        // The pragma frees one page per step, so it has to be stepped to the end.
        let mut statement = self.database.prepare("PRAGMA incremental_vacuum")?;
        let mut rows = statement.query([])?;
        while rows.next()?.is_some() {}
        Ok(())
    }

    /// All entries, newest first, below those that are pinned. Of these the one pinned last is first.
    pub fn entries(&self) -> Result<Vec<Entry>> {
        let mut entries = Vec::new();
        self.visit_entries(|entry| {
            // One that is damaged must not keep all others from being shown.
            entries.extend(entry.ok());
            Ok(())
        })?;
        Ok(entries)
    }

    /// Passes the entries on in this order, also those that are damaged.
    fn visit_entries(&self, mut visit: impl FnMut(Result<Entry>) -> Result<()>) -> Result<()> {
        let mut groups = self.by_entry("SELECT entry, category FROM member")?;
        let mut tags = self.by_entry("SELECT entry, tag FROM tagged ORDER BY tag")?;
        let mut statement = self.database.prepare(
            "SELECT id, kind, entry.time, source, favorite, length, width, height, rich, preview,
                 pin.time IS NOT NULL, size
             FROM entry LEFT JOIN pin ON pin.entry = id
             ORDER BY pin.time DESC NULLS LAST, entry.time DESC",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let id = row.get(0)?;
            let preview = match self.text(row, 9) {
                Ok(preview) => preview,
                Err(error) => {
                    visit(Err(error))?;
                    continue;
                }
            };
            let entry = Entry {
                id,
                kind: match row.get(1)? {
                    1 => Kind::Image,
                    2 => Kind::Files,
                    3 => Kind::Link,
                    _ => Kind::Text,
                },
                time: row.get(2)?,
                source: row.get(3)?,
                favorite: row.get(4)?,
                pinned: row.get(10)?,
                length: row.get::<_, i64>(5)? as usize,
                width: row.get(6)?,
                height: row.get(7)?,
                rich: row.get(8)?,
                size: row.get(11)?,
                preview,
                groups: groups.remove(&id).unwrap_or_default(),
                tags: tags.remove(&id).unwrap_or_default(),
            };
            visit(Ok(entry))?;
        }
        Ok(())
    }

    /// What a query finds for each entry, which has to be in its first column.
    fn by_entry(&self, sql: &str) -> Result<HashMap<i64, Vec<i64>>> {
        let mut found: HashMap<i64, Vec<i64>> = HashMap::new();
        let mut statement = self.database.prepare(sql)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            found.entry(row.get(0)?).or_default().push(row.get(1)?);
        }
        Ok(found)
    }

    fn text(&self, row: &rusqlite::Row, column: usize) -> Result<String> {
        let sealed: Vec<u8> = row.get(column)?;
        Ok(String::from_utf8_lossy(&self.key.decrypt(&sealed)?).into_owned())
    }

    /// A name that is only shown. What it belongs to works without it.
    fn name(&self, row: &rusqlite::Row, column: usize) -> String {
        self.text(row, column)
            .unwrap_or_else(|_| NAMELESS.to_owned())
    }

    pub fn payload(&self, entry: i64, format: Format) -> Result<Option<Vec<u8>>> {
        let mut whole = Vec::new();
        let is_there = self.read_parts(entry, format, |part, length| {
            whole.reserve_exact(length - whole.len());
            whole.extend_from_slice(part);
            true
        })?;
        Ok(is_there.then_some(whole))
    }

    /// Passes the data of a format on in parts, with the length of the whole, until `visit` returns
    /// `false`. Returns whether the entry has this format.
    pub fn read_parts(
        &self,
        entry: i64,
        format: Format,
        mut visit: impl FnMut(&[u8], usize) -> bool,
    ) -> Result<bool> {
        // One statement sees one state, whatever the other process writes meanwhile.
        let mut statement = self.database.prepare_cached(
            "SELECT payload.data, part.data FROM payload LEFT JOIN part USING (entry, format)
             WHERE entry = ?1 AND format = ?2 ORDER BY position",
        )?;
        let mut rows = statement.query(params![entry, format as i64])?;
        let (mut position, mut length, mut read) = (0, 0, 0);
        while let Some(row) = rows.next()? {
            let head = row.get_ref(0)?.as_blob()?;
            let Some(part) = row.get_ref(1)?.as_blob_or_null()? else {
                let data = self.key.decrypt(head)?;
                visit(&data, data.len());
                return Ok(true);
            };
            if position == 0 {
                length = self.whole_length(head)?;
            }
            let part = self.key.decrypt_as(&role(head, position), part)?;
            position += 1;
            read += part.len();
            if read > length {
                return Err(DAMAGED.into());
            }
            if !visit(&part, length) {
                return Ok(true);
            }
        }
        if read < length {
            return Err(DAMAGED.into());
        }
        Ok(position > 0)
    }

    /// The length of the data of a format, which is known without reading it.
    pub fn length(&self, entry: i64, format: Format) -> Result<Option<usize>> {
        let mut statement = self.database.prepare_cached(
            "SELECT length(data), CASE WHEN EXISTS
                 (SELECT 1 FROM part WHERE part.entry = ?1 AND part.format = ?2) THEN data END
             FROM payload WHERE entry = ?1 AND format = ?2",
        )?;
        let found = statement.query_row(params![entry, format as i64], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Option<Vec<u8>>>(1)?))
        });
        Ok(match found.optional()? {
            Some((_, Some(head))) => Some(self.whole_length(&head)?),
            Some((length, None)) => Some(length as usize - OVERHEAD),
            None => None,
        })
    }

    /// The length of data that is stored in parts.
    fn whole_length(&self, head: &[u8]) -> Result<usize> {
        let length = self.key.decrypt_as(HEAD, head)?;
        Ok(u64::from_le_bytes(length.try_into().map_err(|_| DAMAGED)?) as usize)
    }

    /// The complete picture of an entry as a file.
    pub fn picture(&self, entry: i64) -> Result<Option<Vec<u8>>> {
        match self.payload(entry, Format::Png)? {
            None => self.payload(entry, Format::Original),
            png => Ok(png),
        }
    }

    pub fn set_favorite(&self, entry: i64, favorite: bool) -> Result<()> {
        self.database.execute(
            "UPDATE entry SET favorite = ?2 WHERE id = ?1",
            params![entry, favorite],
        )?;
        Ok(())
    }

    pub fn set_pinned(&self, entry: i64, pinned: bool, now: i64) -> Result<()> {
        if pinned {
            // Clock changes must not put it below those that were pinned before.
            self.database.execute(
                "INSERT OR REPLACE INTO pin (entry, time)
                 VALUES (?1, (SELECT max(?2, coalesce(max(time) + 1, ?2)) FROM pin))",
                [entry, now],
            )?;
        } else {
            self.database
                .execute("DELETE FROM pin WHERE entry = ?1", [entry])?;
        }
        Ok(())
    }

    fn source_id(&self, path: &Path, name: &str) -> Result<i64> {
        let text = path.to_string_lossy();
        let hash = self
            .key
            .fingerprint(&[b"source ", text.to_lowercase().as_bytes()])?;
        let known: Option<i64> = self
            .database
            .query_row(
                "SELECT id FROM source WHERE hash = ?1",
                [hash.as_slice()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = known {
            return Ok(id);
        }
        self.database.execute(
            "INSERT INTO source (hash, path, name) VALUES (?1, ?2, ?3)",
            params![
                hash.as_slice(),
                self.key.encrypt(text.as_bytes())?,
                self.key.encrypt(name.as_bytes())?
            ],
        )?;
        Ok(self.database.last_insert_rowid())
    }

    /// The fingerprint of what is in an entry.
    pub fn fingerprint(&self, entry: i64) -> Result<Option<Fingerprint>> {
        let mut statement = self
            .database
            .prepare("SELECT hash FROM entry WHERE id = ?1")?;
        let found = statement.query_row([entry], |row| row.get(0));
        Ok(found.optional()?)
    }

    /// Path and name of the source of the entry with this content.
    pub fn source_of(&self, fingerprint: &Fingerprint) -> Result<Option<(PathBuf, String)>> {
        let mut statement = self.database.prepare(
            "SELECT path, name FROM source WHERE id = (SELECT source FROM entry WHERE hash = ?1)",
        )?;
        let mut rows = statement.query([fingerprint.as_slice()])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let path = self.text(row, 0).ok();
        Ok(path.map(|path| (path.into(), self.name(row, 1))))
    }

    pub fn sources(&self) -> Result<HashMap<i64, Source>> {
        let mut statement = self
            .database
            .prepare("SELECT id, path, name, icon FROM source")?;
        let mut rows = statement.query([])?;
        let mut sources = HashMap::new();
        while let Some(row) = rows.next()? {
            let source = Source {
                path: PathBuf::from(self.text(row, 1).unwrap_or_default()),
                name: self.name(row, 2),
                icon: row.get(3)?,
            };
            sources.insert(row.get(0)?, source);
        }
        Ok(sources)
    }

    pub fn set_source_icon(&self, source: i64, icon: &[u8]) -> Result<()> {
        self.database.execute(
            "UPDATE source SET icon = ?2 WHERE id = ?1",
            params![source, icon],
        )?;
        Ok(())
    }

    /// What is known about the icon of a site, `None` if it was never asked.
    pub fn site_icon(&self, site: &str) -> Result<Option<SiteIcon>> {
        let hash = self.hash_of_site(site)?;
        let mut statement = self
            .database
            .prepare_cached("SELECT icon, due FROM site WHERE hash = ?1")?;
        let mut rows = statement.query([hash.as_slice()])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let file: Option<Vec<u8>> = row.get(0)?;
        Ok(Some(SiteIcon {
            file: file
                .map(|file| self.key.decrypt_as(&hash, &file))
                .transpose()?,
            due: row.get(1)?,
        }))
    }

    /// Keeps the icon of a site, as long as all of them take less than `most` bytes. One that is
    /// known stays if there is none now.
    pub fn set_site_icon(&self, site: &str, icon: &SiteIcon, most: i64) -> Result<()> {
        let hash = self.hash_of_site(site)?;
        let file = icon.file.as_ref();
        let file = file.map(|file| self.key.encrypt_as(&hash, file));
        self.database.execute(
            "INSERT INTO site (hash, icon, due) VALUES (?1, ?2, ?3)
             ON CONFLICT (hash) DO UPDATE SET icon = coalesce(?2, icon), due = ?3",
            params![hash.as_slice(), file.transpose()?, icon.due],
        )?;
        // It does not matter any more that these had none.
        self.database.execute(
            "DELETE FROM site WHERE icon IS NULL AND due < ?1",
            [now_ms()],
        )?;
        self.limit_site_icons(most)
    }

    pub fn delete_site_icon(&self, site: &str) -> Result<()> {
        let hash = self.hash_of_site(site)?;
        self.database
            .execute("DELETE FROM site WHERE hash = ?1", [hash.as_slice()])?;
        Ok(())
    }

    /// Deletes the oldest icons of sites if they take more than `most` bytes. Those that were asked
    /// for last are the last to be asked for again.
    pub fn limit_site_icons(&self, most: i64) -> Result<()> {
        let deleted = self.database.execute(
            "DELETE FROM site WHERE hash IN (SELECT hash FROM
                 (SELECT hash, sum(length(icon)) OVER (ORDER BY due DESC, hash) AS total
                  FROM site WHERE icon IS NOT NULL)
             WHERE total > ?1)",
            [most],
        )?;
        if deleted > 0 {
            self.release_space()?;
        }
        Ok(())
    }

    /// The database does not tell which sites these are.
    fn hash_of_site(&self, site: &str) -> Result<Fingerprint> {
        self.key.fingerprint(&[b"site ", site.as_bytes()])
    }

    /// Number of icons of sites and how much space they take.
    pub fn site_icons(&self) -> Result<(i64, i64)> {
        let sql = "SELECT count(icon), coalesce(sum(length(icon)), 0) FROM site";
        let row = |row: &rusqlite::Row| Ok((row.get(0)?, row.get(1)?));
        Ok(self.database.query_row(sql, [], row)?)
    }

    pub fn clear_site_icons(&self) -> Result<()> {
        self.database.execute("DELETE FROM site", [])?;
        self.release_space()
    }

    pub fn groups(&self) -> Result<Vec<Group>> {
        let mut statement = self
            .database
            .prepare("SELECT id, name FROM category ORDER BY position, id")?;
        let mut rows = statement.query([])?;
        let mut groups = Vec::new();
        while let Some(row) = rows.next()? {
            groups.push(Group {
                id: row.get(0)?,
                name: self.name(row, 1),
            });
        }
        Ok(groups)
    }

    pub fn add_group(&self, name: &str) -> Result<i64> {
        self.database.execute(
            "INSERT INTO category (name, position)
             VALUES (?1, (SELECT coalesce(max(position), 0) + 1 FROM category))",
            [self.key.encrypt(name.as_bytes())?],
        )?;
        Ok(self.database.last_insert_rowid())
    }

    pub fn rename_group(&self, group: i64, name: &str) -> Result<()> {
        self.database.execute(
            "UPDATE category SET name = ?2 WHERE id = ?1",
            params![group, self.key.encrypt(name.as_bytes())?],
        )?;
        Ok(())
    }

    /// Removes the group; its entries stay in the history.
    pub fn delete_group(&self, group: i64) -> Result<()> {
        self.database
            .execute("DELETE FROM category WHERE id = ?1", [group])?;
        Ok(())
    }

    pub fn set_member(&self, group: i64, entry: i64, member: bool) -> Result<()> {
        let sql = if member {
            "INSERT OR IGNORE INTO member (category, entry) VALUES (?1, ?2)"
        } else {
            "DELETE FROM member WHERE category = ?1 AND entry = ?2"
        };
        self.database.execute(sql, [group, entry])?;
        Ok(())
    }

    /// The oldest one first.
    pub fn tags(&self) -> Result<Vec<Tag>> {
        let mut statement = self
            .database
            .prepare("SELECT id, name, hue FROM tag ORDER BY id")?;
        let mut rows = statement.query([])?;
        let mut tags = Vec::new();
        while let Some(row) = rows.next()? {
            let hue: i64 = row.get(2)?;
            tags.push(Tag {
                id: row.get(0)?,
                name: self.name(row, 1),
                // A later version may know more of them.
                hue: Hue::ALL.get(hue as usize).copied().unwrap_or(Hue::Sage),
            });
        }
        Ok(tags)
    }

    /// Returns the tag that has this name already, if there is one. A new one gets a color that few
    /// others have.
    pub fn add_tag(&self, name: &str) -> Result<i64> {
        let tags = self.tags()?;
        if let Some(tag) = tag_called(&tags, name) {
            return Ok(tag);
        }
        self.database.execute(
            "INSERT INTO tag (name, hue) VALUES (?1, ?2)",
            params![
                self.key.encrypt(name.as_bytes())?,
                Hue::for_new(&tags) as i64
            ],
        )?;
        Ok(self.database.last_insert_rowid())
    }

    pub fn set_hue(&self, tag: i64, hue: Hue) -> Result<()> {
        self.database
            .execute("UPDATE tag SET hue = ?2 WHERE id = ?1", [tag, hue as i64])?;
        Ok(())
    }

    pub fn rename_tag(&self, tag: i64, name: &str) -> Result<()> {
        if tag_called(&self.tags()?, name).is_some_and(|other| other != tag) {
            return Err(format!("已经有标签“{name}”了").into());
        }
        self.database.execute(
            "UPDATE tag SET name = ?2 WHERE id = ?1",
            params![tag, self.key.encrypt(name.as_bytes())?],
        )?;
        Ok(())
    }

    /// Removes the tag from all entries, which stay in the history.
    pub fn delete_tag(&self, tag: i64) -> Result<()> {
        self.database
            .execute("DELETE FROM tag WHERE id = ?1", [tag])?;
        Ok(())
    }

    /// Makes many changes at once, which takes much less time than one after another, or none of them
    /// if one fails.
    pub fn together(&self, change: impl FnOnce() -> Result<()>) -> Result<()> {
        let behavior = TransactionBehavior::Immediate;
        let transaction = Transaction::new_unchecked(&self.database, behavior)?;
        change()?;
        Ok(transaction.commit()?)
    }

    pub fn has_entry(&self, id: i64) -> Result<bool> {
        let sql = "SELECT EXISTS (SELECT 1 FROM entry WHERE id = ?1)";
        Ok(self.database.query_row(sql, [id], |row| row.get(0))?)
    }

    pub fn set_tagged(&self, tag: i64, entry: i64, tagged: bool) -> Result<()> {
        let sql = if tagged {
            // The entry may have been cleaned up meanwhile.
            "INSERT OR IGNORE INTO tagged (tag, entry) SELECT ?1, id FROM entry WHERE id = ?2"
        } else {
            "DELETE FROM tagged WHERE tag = ?1 AND entry = ?2"
        };
        self.database.execute(sql, [tag, entry])?;
        Ok(())
    }

    pub fn usage(&self) -> Result<Usage> {
        let sum = |condition: &str| -> Result<(i64, i64)> {
            let sql =
                format!("SELECT count(*), coalesce(sum(size), 0) FROM entry WHERE {condition}");
            Ok(self
                .database
                .query_row(&sql, [], |row| Ok((row.get(0)?, row.get(1)?)))?)
        };
        let (count, bytes) = sum(TEMPORARY)?;
        let (kept_count, kept_bytes) = sum(&format!("NOT ({TEMPORARY})"))?;
        Ok(Usage {
            count,
            bytes,
            kept_count,
            kept_bytes,
        })
    }

    pub fn setting(&self, name: &str) -> Result<Option<String>> {
        Ok(self
            .database
            .query_row("SELECT value FROM setting WHERE name = ?1", [name], |row| {
                row.get(0)
            })
            .optional()?)
    }

    pub fn set_setting(&self, name: &str, value: &str) -> Result<()> {
        self.database.execute(
            "INSERT INTO setting (name, value) VALUES (?1, ?2)
             ON CONFLICT (name) DO UPDATE SET value = ?2",
            [name, value],
        )?;
        Ok(())
    }

    /// Writes a complete copy of the history into another directory.
    pub fn copy_to(&self, from: &Path, to: &Path) -> Result<()> {
        std::fs::create_dir_all(to)?;
        let target = to.join(DATABASE);
        if target.exists() || to.join(KEY).exists() {
            return Err("这个文件夹里已经有 Xuan 的数据".into());
        }
        let copy = || -> Result<()> {
            self.database
                .execute("VACUUM INTO ?1", [target.to_string_lossy()])?;
            std::fs::copy(from.join(KEY), to.join(KEY))?;
            Ok(())
        };
        copy().inspect_err(|_| {
            let _ = std::fs::remove_file(&target);
        })
    }
}

/// The tag with this name in any case, which two tags never share.
fn tag_called(tags: &[Tag], name: &str) -> Option<i64> {
    let name = name.to_lowercase();
    let mut tags = tags.iter();
    tags.find(|tag| tag.name.to_lowercase() == name)
        .map(|tag| tag.id)
}

/// Moves the star, pin, groups, tags and place of an entry to the one with the same content and
/// deletes it.
fn merge(transaction: &Transaction, gone: i64, kept: i64) -> Result<()> {
    for sql in [
        "UPDATE entry SET (favorite, time) =
             (SELECT max(entry.favorite, favorite), max(entry.time, time)
              FROM entry AS gone WHERE gone.id = ?1)
         WHERE id = ?2",
        "INSERT OR IGNORE INTO member (category, entry)
         SELECT category, ?2 FROM member WHERE entry = ?1 AND ?2 IN (SELECT id FROM entry)",
        "INSERT OR IGNORE INTO tagged (tag, entry)
         SELECT tag, ?2 FROM tagged WHERE entry = ?1 AND ?2 IN (SELECT id FROM entry)",
        "INSERT OR IGNORE INTO pin (entry, time)
         SELECT ?2, time FROM pin WHERE entry = ?1 AND ?2 IN (SELECT id FROM entry)",
        "DELETE FROM entry WHERE id = ?1 AND ?2 IN (SELECT id FROM entry)",
    ] {
        transaction.execute(sql, [gone, kept])?;
    }
    Ok(())
}

/// The space that data takes in the history.
fn space(data: &[u8]) -> i64 {
    let parts = match data.len() {
        ..=PART => 0,
        length => length.div_ceil(PART),
    };
    let head = if parts > 0 {
        size_of::<u64>() + OVERHEAD
    } else {
        0
    };
    (head + parts.max(1) * OVERHEAD + data.len()) as i64
}

fn space_of(entry: &NewEntry) -> i64 {
    entry.payloads.iter().map(|(_, data)| space(data)).sum()
}

fn is_rich(entry: &NewEntry) -> bool {
    let mut formats = entry.payloads.iter().map(|(format, _)| format);
    formats.any(|format| matches!(format, Format::Html | Format::Rtf))
}

/// Whether the history has the formats that should be known.
fn has_formats(transaction: &Transaction, entry: &NewEntry) -> Result<bool> {
    let mut statement = transaction.prepare(
        "SELECT 1 FROM payload WHERE entry = (SELECT id FROM entry WHERE hash = ?1) AND format = ?2",
    )?;
    for format in &entry.known {
        if !statement.exists(params![entry.fingerprint.as_slice(), *format as i64])? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Returns `false` if the entry is gone.
fn update(transaction: &Transaction, key: &Key, id: i64, entry: &NewEntry) -> Result<bool> {
    let changed = transaction.execute(
        "UPDATE OR IGNORE entry SET kind = ?2, hash = ?3, size = ?4, length = ?5, width = ?6,
             height = ?7, rich = ?8, preview = ?9
         WHERE id = ?1",
        params![
            id,
            entry.kind as i64,
            entry.fingerprint.as_slice(),
            space_of(entry),
            entry.length as i64,
            entry.width,
            entry.height,
            is_rich(entry),
            key.encrypt(entry.preview.as_bytes())?
        ],
    )?;
    if changed > 0 {
        write_payloads(transaction, key, id, entry, &[])?;
    }
    Ok(changed > 0)
}

/// Replaces what an entry consists of, but for the formats that are `kept`.
fn write_payloads(
    transaction: &Transaction,
    key: &Key,
    id: i64,
    entry: &NewEntry,
    kept: &[Format],
) -> Result<()> {
    let numbers: Vec<_> = kept.iter().map(|it| (*it as i64).to_string()).collect();
    let others = format!("entry = ?1 AND format NOT IN ({})", numbers.join(", "));
    transaction.execute(&format!("DELETE FROM payload WHERE {others}"), [id])?;
    let mut is_there =
        transaction.prepare("SELECT 1 FROM payload WHERE entry = ?1 AND format = ?2")?;
    for (format, data) in &entry.payloads {
        if !is_there.exists([id, *format as i64])? {
            write_payload(transaction, key, id, *format, data)?;
        }
    }
    Ok(())
}

/// What the first of several parts is encrypted as: the length of them all.
const HEAD: &[u8] = b"parts";

/// What a part is encrypted as: the one in this place of the data with this head. So parts cannot
/// change places, and none can be missing.
fn role(head: &[u8], position: u64) -> Vec<u8> {
    [head, &position.to_le_bytes()].concat()
}

/// Replaces a format of an entry.
fn write_payload(
    transaction: &Transaction,
    key: &Key,
    entry: i64,
    format: Format,
    data: &[u8],
) -> Result<()> {
    let is_long = data.len() > PART;
    let head = if is_long {
        key.encrypt_as(HEAD, &(data.len() as u64).to_le_bytes())?
    } else {
        key.encrypt(data)?
    };
    transaction.execute(
        "INSERT OR REPLACE INTO payload (entry, format, data) VALUES (?1, ?2, ?3)",
        params![entry, format as i64, head],
    )?;
    if is_long {
        let mut statement = transaction
            .prepare("INSERT INTO part (entry, format, position, data) VALUES (?1, ?2, ?3, ?4)")?;
        for (position, part) in (0..).zip(data.chunks(PART)) {
            let part = key.encrypt_as(&role(&head, position), part)?;
            statement.execute(params![entry, format as i64, position as i64, part])?;
        }
    }
    Ok(())
}

/// Notes how much space an entry takes and whether it has formatting, from what is there.
fn count_formats(transaction: &Transaction, entry: i64) -> Result<()> {
    transaction.execute(
        "UPDATE entry SET (size, rich) =
             (SELECT coalesce(sum(length(data)), 0) +
                  (SELECT coalesce(sum(length(data)), 0) FROM part WHERE entry = ?1),
                  coalesce(max(format IN (?2, ?3)), 0)
              FROM payload WHERE entry = ?1)
         WHERE id = ?1",
        params![entry, Format::Html as i64, Format::Rtf as i64],
    )?;
    Ok(())
}

/// Whether there is a history in `directory`.
pub fn exists(directory: &Path) -> bool {
    directory.join(DATABASE).exists()
}

/// Whether that history can be read, so that opening it changes nothing.
pub fn is_ready(directory: &Path) -> bool {
    let key = directory.join(KEY);
    exists(directory) && key.exists() && Key::load_or_create(&key).is_ok()
}

/// Deletes the files that make up a history.
pub fn remove_files(directory: &Path) {
    for name in FILES {
        let _ = std::fs::remove_file(directory.join(name));
    }
}

/// Deletes the histories that were set aside.
pub fn remove_unreadable(directory: &Path) {
    let items = std::fs::read_dir(directory).into_iter().flatten().flatten();
    for item in items {
        if item.file_name().to_string_lossy().starts_with(UNREADABLE) {
            remove_files(&item.path());
            let _ = std::fs::remove_dir(item.path());
        }
    }
}

fn set_aside(directory: &Path) -> Result<()> {
    let target = directory.join(format!("{UNREADABLE}{}", crate::win::now_ms()));
    std::fs::create_dir_all(&target)?;
    for name in FILES {
        if directory.join(name).exists() {
            std::fs::rename(directory.join(name), target.join(name))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::test_dir;
    use std::hash::{DefaultHasher, Hash, Hasher};

    const LIMIT: Limit = Limit {
        count: 500,
        bytes: 1 << 30,
    };

    /// Different for different content.
    fn fingerprint(content: &str) -> Fingerprint {
        let mut hasher = DefaultHasher::new();
        content.hash(&mut hasher);
        let mut fingerprint = [0; 32];
        fingerprint[..8].copy_from_slice(&hasher.finish().to_le_bytes());
        fingerprint
    }

    fn text(content: &str) -> NewEntry {
        NewEntry {
            kind: Kind::Text,
            fingerprint: fingerprint(content),
            preview: content.chars().take(PREVIEW_LENGTH).collect(),
            length: content.chars().count(),
            width: 0,
            height: 0,
            payloads: vec![(Format::Text, content.as_bytes().to_vec())],
            known: Vec::new(),
            later: Vec::new(),
        }
    }

    fn previews(store: &Store) -> Vec<String> {
        store
            .entries()
            .unwrap()
            .into_iter()
            .map(|entry| entry.preview)
            .collect()
    }

    #[test]
    fn history_survives_reopening_and_is_not_readable_on_disk() {
        let dir = test_dir("store-reopen");
        let source = (Path::new("C:\\app\\secret-app.exe"), "机密应用");
        let mut store = Store::open(&dir).unwrap();
        store
            .add(&text("hunter2-secret"), Some(source), 1, LIMIT)
            .unwrap();
        store.add_group("机密分组").unwrap();
        store.add_tag("机密标签").unwrap();
        for name in ["history.db", "history.db-wal"] {
            let raw = std::fs::read(dir.join(name)).unwrap();
            for needle in ["hunter2", "secret-app", "机密"] {
                assert!(
                    !raw.windows(needle.len())
                        .any(|part| part == needle.as_bytes())
                );
            }
        }
        drop(store);
        let store = Store::open(&dir).unwrap();
        let entry = store.entries().unwrap().remove(0);
        assert_eq!(entry.preview, "hunter2-secret");
        assert_eq!(
            store.sources().unwrap()[&entry.source.unwrap()].name,
            "机密应用"
        );
        assert_eq!(
            store.payload(entry.id, Format::Text).unwrap().unwrap(),
            b"hunter2-secret"
        );
    }

    #[test]
    fn repeated_content_moves_to_the_front_with_new_source_and_formats() {
        let mut store = Store::open(&test_dir("store-merge")).unwrap();
        let mut rich = text("a");
        rich.payloads.push((Format::Html, b"<b>a</b>".to_vec()));
        let first = store
            .add(&rich, Some((Path::new("one.exe"), "One")), 1, LIMIT)
            .unwrap();
        store.add(&text("b"), None, 2, LIMIT).unwrap();
        store.set_favorite(first.unwrap(), true).unwrap();
        let again = store
            .add(&text("a"), Some((Path::new("two.exe"), "Two")), 3, LIMIT)
            .unwrap();
        assert_eq!(first, again);
        assert_eq!(previews(&store), ["a", "b"]);
        let entry = store.entries().unwrap().remove(0);
        assert!(entry.favorite && !entry.rich);
        assert_eq!(store.sources().unwrap()[&entry.source.unwrap()].name, "Two");
        assert!(store.payload(entry.id, Format::Html).unwrap().is_none());
    }

    #[test]
    fn changed_entries_keep_their_place_star_groups_and_tags() {
        let mut store = Store::open(&test_dir("store-replace")).unwrap();
        let mut rich = text("a");
        rich.payloads.push((Format::Html, b"<b>a</b>".to_vec()));
        let source = Some((Path::new("one.exe"), "One"));
        let id = store.add(&rich, source, 1, LIMIT).unwrap().unwrap();
        let same = store.add(&text("c"), None, 2, LIMIT).unwrap().unwrap();
        store.add(&text("b"), None, 3, LIMIT).unwrap();
        let (one, two) = (
            store.add_group("一").unwrap(),
            store.add_group("二").unwrap(),
        );
        store.set_member(one, id, true).unwrap();
        store.set_member(two, same, true).unwrap();
        store.set_favorite(same, true).unwrap();
        let tags = ["甲", "乙", "丙"].map(|name| store.add_tag(name).unwrap());
        for (tag, entry) in [(0, same), (1, id), (1, same), (2, id)] {
            store.set_tagged(tags[tag], entry, true).unwrap();
        }

        assert!(store.replace(id, &text("a2"), LIMIT).unwrap());
        assert_eq!(previews(&store), ["b", "c", "a2"]);
        assert!(store.payload(id, Format::Html).unwrap().is_none());

        // The same content is there already, so both become one.
        assert!(store.replace(id, &text("c"), LIMIT).unwrap());
        assert_eq!(previews(&store), ["b", "c"]);
        let entry = store.entries().unwrap().remove(1);
        assert_eq!((entry.id, entry.time), (id, 2));
        assert!(entry.favorite && !entry.rich && entry.source.is_some());
        assert_eq!(entry.groups.len(), 2);
        assert_eq!(entry.tags, tags);
        // Saving without a change is no conflict with itself.
        assert!(store.replace(id, &text("c"), LIMIT).unwrap());

        store.delete(&[id]).unwrap();
        assert!(!store.replace(id, &text("b"), LIMIT).unwrap());
        assert_eq!(previews(&store), ["b"]);
    }

    #[test]
    fn a_changed_entry_is_not_deleted_for_its_new_size() {
        let mut store = Store::open(&test_dir("store-replace-limit")).unwrap();
        let limit = Limit {
            count: 500,
            bytes: 3000,
        };
        let old = store.add(&text("old"), None, 1, limit).unwrap().unwrap();
        store.add(&text("a"), None, 2, limit).unwrap();
        let large = "b".repeat(1500);
        store.add(&text(&large), None, 3, limit).unwrap();
        // The changed entry is the oldest one, and there is no room for all of them any more.
        assert!(store.replace(old, &text(&"x".repeat(2000)), limit).unwrap());
        let left: Vec<_> = store.entries().unwrap().iter().map(|e| e.id).collect();
        assert!(left.contains(&old) && left.len() == 1, "{left:?}");
        assert!(store.usage().unwrap().bytes <= limit.bytes);
    }

    #[test]
    fn formats_that_come_later_are_not_added_to_other_content() {
        let mut store = Store::open(&test_dir("store-attach")).unwrap();
        let id = store.add(&text("a"), None, 1, LIMIT).unwrap().unwrap();
        let known = text("a").fingerprint;
        let html = |store: &Store| store.payload(id, Format::Html).unwrap();
        let limit = Limit {
            count: 1,
            bytes: 100,
        };
        let large = (Format::Html, [1; 90].as_slice());
        store.attach((id, &known), large, limit).unwrap();
        assert!(html(&store).is_none(), "no room for that much");
        store.replace(id, &text("b"), LIMIT).unwrap();
        store.attach((id, &known), large, LIMIT).unwrap();
        assert!(html(&store).is_none());
        let known = text("b").fingerprint;
        store.attach((id, &known), large, LIMIT).unwrap();
        assert!(html(&store).is_some() && store.entries().unwrap()[0].rich);
        store.delete(&[id]).unwrap();
        store.attach((id, &known), large, LIMIT).unwrap();
    }

    fn file(path: &str) -> NewEntry {
        NewEntry {
            kind: Kind::Files,
            ..text(path)
        }
    }

    fn picture(path: &str, content: &str) -> NewEntry {
        NewEntry {
            kind: Kind::Image,
            fingerprint: fingerprint(content),
            width: 30,
            height: 20,
            payloads: vec![
                (Format::Original, content.into()),
                (Format::Thumbnail, b"small".to_vec()),
                (Format::Files, path.into()),
            ],
            ..text(path)
        }
    }

    #[test]
    fn a_copy_waits_until_the_other_process_has_written() {
        let directory = test_dir("store-busy");
        let mut store = Store::open(&directory).unwrap();
        let mut other = Store::open(&directory).unwrap();
        let (sender, writes) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            let transaction = other.database.transaction().unwrap();
            transaction
                .execute("INSERT INTO setting (name, value) VALUES ('a', 'b')", [])
                .unwrap();
            sender.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(200));
            transaction.commit().unwrap();
        });
        writes.recv().unwrap();
        assert!(store.add(&text("copy"), None, 1, LIMIT).unwrap().is_some());
        writer.join().unwrap();
    }

    #[test]
    fn the_history_opens_while_the_other_process_writes() {
        let directory = test_dir("store-open-busy");
        let mut other = Store::open(&directory).unwrap();
        other.add(&text("before"), None, 1, LIMIT).unwrap();
        let transaction = other.database.transaction().unwrap();
        transaction.execute("DELETE FROM entry", []).unwrap();
        let start = std::time::Instant::now();
        let store = Store::open(&directory).unwrap();
        assert_eq!(previews(&store), ["before"]);
        // Otherwise it would wait for five seconds and then fail.
        assert!(start.elapsed() < Duration::from_secs(2));
        transaction.rollback().unwrap();
    }

    #[test]
    fn a_file_gets_its_picture_only_while_it_is_that_file() {
        let mut store = Store::open(&test_dir("store-complete")).unwrap();
        let id = store.add(&file("a"), None, 1, LIMIT).unwrap().unwrap();
        let read = picture("a", "picture");
        assert_eq!(store.complete((id, 0), &read, LIMIT).unwrap(), None);
        assert_eq!(store.complete((id, 1), &read, LIMIT).unwrap(), Some(id));
        assert_eq!(store.entries().unwrap()[0].kind, Kind::Image);
        // Changed by the user before the file was read once more.
        store.replace(id, &picture("", "changed"), LIMIT).unwrap();
        assert_eq!(store.complete((id, 1), &read, LIMIT).unwrap(), None);
        let kept = store.payload(id, Format::Original).unwrap();
        assert_eq!(kept.as_deref(), Some(b"changed".as_slice()));

        // The picture was copied again meanwhile. That entry stays and gets everything.
        let old = store.add(&file("b"), None, 2, LIMIT).unwrap().unwrap();
        store.set_favorite(old, true).unwrap();
        let group = store.add_group("一").unwrap();
        store.set_member(group, old, true).unwrap();
        let tag = store.add_tag("一").unwrap();
        store.set_tagged(tag, old, true).unwrap();
        let new = store.add(&read, None, 3, LIMIT).unwrap().unwrap();
        let again = picture("b", "picture");
        assert_eq!(store.complete((old, 2), &again, LIMIT).unwrap(), Some(new));
        let entries = store.entries().unwrap();
        assert_eq!((entries.len(), entries[0].id), (2, new));
        assert!(entries[0].favorite && entries[0].groups == [group]);
        assert_eq!(entries[0].tags, [tag]);
        assert_eq!(store.complete((old, 2), &again, LIMIT).unwrap(), None);
        let path = |store: &Store, id| store.payload(id, Format::Files).unwrap();
        // The later copy came from the other file.
        assert_eq!(path(&store, new).as_deref(), Some(b"a".as_slice()));
    }

    #[test]
    fn a_picture_learns_its_file_when_both_become_one() {
        let mut store = Store::open(&test_dir("store-complete-file")).unwrap();
        let mut shot = picture("", "picture");
        shot.payloads.retain(|(format, _)| *format != Format::Files);
        let (first, second) = (
            Some((Path::new("shot.exe"), "Shot")),
            Some((Path::new("explorer.exe"), "Explorer")),
        );
        let source = |store: &Store| {
            let entry = store.entries().unwrap().remove(0);
            store.sources().unwrap()[&entry.source.unwrap()]
                .name
                .clone()
        };
        let id = store.add(&shot, first, 2, LIMIT).unwrap().unwrap();
        for (path, time, expected) in [("later", 3, "Explorer"), ("last", 4, "Explorer")] {
            let copied = store
                .add(&file(path), second, time, LIMIT)
                .unwrap()
                .unwrap();
            let read = picture(path, "picture");
            assert_eq!(
                store.complete((copied, time), &read, LIMIT).unwrap(),
                Some(id)
            );
            let entry = store.entries().unwrap().remove(0);
            assert_eq!((entry.id, entry.time, &*entry.preview), (id, time, path));
            assert_eq!(source(&store), expected);
        }
        // The picture is the later copy, but did not come with a file.
        let copied = store.add(&file("old"), second, 5, LIMIT).unwrap().unwrap();
        store.add(&shot, first, 6, LIMIT).unwrap();
        let read = picture("old", "picture");
        assert_eq!(store.complete((copied, 5), &read, LIMIT).unwrap(), Some(id));
        assert_eq!(store.entries().unwrap()[0].preview, "old");
        assert_eq!(source(&store), "Shot");
    }

    #[test]
    fn looking_at_a_file_deletes_nothing() {
        let mut store = Store::open(&test_dir("store-complete-limit")).unwrap();
        let limit = Limit {
            count: 500,
            bytes: 3000,
        };
        let id = store.add(&file("a"), None, 1, limit).unwrap().unwrap();
        store.add(&text(&"b".repeat(1500)), None, 2, limit).unwrap();
        let large = picture("a", &"p".repeat(2000));
        assert_eq!(store.complete((id, 1), &large, limit).unwrap(), Some(id));
        let entries = store.entries().unwrap();
        assert_eq!((entries.len(), entries[1].kind), (2, Kind::Files));
        // It is shown anyway.
        assert_eq!((entries[1].width, entries[1].height), (30, 20));
        assert!(store.payload(id, Format::Thumbnail).unwrap().is_some());
        // Kept entries take no space from the others.
        let kept = store.add(&file("c"), None, 3, limit).unwrap().unwrap();
        store.set_favorite(kept, true).unwrap();
        let large = picture("c", &"q".repeat(2000));
        assert_eq!(
            store.complete((kept, 3), &large, limit).unwrap(),
            Some(kept)
        );
        assert!(store.payload(kept, Format::Original).unwrap().is_some());
    }

    #[test]
    fn pictures_of_files_are_kept_until_the_next_copy() {
        let mut store = Store::open(&test_dir("store-thumbnail")).unwrap();
        let files = file("C:\\a.png");
        let id = store.add(&files, None, 1, LIMIT).unwrap().unwrap();
        let before = store.usage().unwrap().bytes;
        store.set_thumbnail((id, 0), (10, 10), b"old").unwrap();
        assert_eq!(store.entries().unwrap()[0].width, 0);
        store.set_thumbnail((id, 1), (30, 20), b"picture").unwrap();
        store.set_thumbnail((id, 1), (60, 40), b"late").unwrap();
        let entry = store.entries().unwrap().remove(0);
        assert_eq!((entry.width, entry.height), (30, 20));
        let kept = store.payload(id, Format::Thumbnail).unwrap();
        assert_eq!(kept.as_deref(), Some(b"picture".as_slice()));
        assert!(store.usage().unwrap().bytes > before);
        store.add(&files, None, 2, LIMIT).unwrap();
        assert_eq!(store.entries().unwrap()[0].width, 0);
        assert!(store.payload(id, Format::Thumbnail).unwrap().is_none());
    }

    #[test]
    fn limits_drop_the_oldest_but_never_kept_entries() {
        let mut store = Store::open(&test_dir("store-limit")).unwrap();
        let limit = Limit {
            count: 2,
            bytes: 1 << 20,
        };
        let favorite = store
            .add(&text("favorite"), None, 1, limit)
            .unwrap()
            .unwrap();
        store.set_favorite(favorite, true).unwrap();
        let grouped = store
            .add(&text("grouped"), None, 2, limit)
            .unwrap()
            .unwrap();
        let group = store.add_group("工作").unwrap();
        let other = store.add_group("其他").unwrap();
        store.set_member(group, grouped, true).unwrap();
        store.set_member(other, grouped, true).unwrap();
        for (index, name) in ["a", "b", "c"].iter().enumerate() {
            store
                .add(&text(name), None, 3 + index as i64, limit)
                .unwrap();
        }
        assert_eq!(previews(&store), ["c", "b", "grouped", "favorite"]);
        let usage = store.usage().unwrap();
        assert_eq!((usage.count, usage.kept_count), (2, 2));

        // One group left still protects it; none does not.
        store.delete_group(other).unwrap();
        store.enforce(limit).unwrap();
        assert_eq!(previews(&store).len(), 4);
        store.set_member(group, grouped, false).unwrap();
        store.enforce(limit).unwrap();
        assert_eq!(previews(&store), ["c", "b", "favorite"]);
        store.clear().unwrap();
        assert_eq!(previews(&store), ["favorite"]);
    }

    #[test]
    fn tags_do_not_keep_an_entry() {
        let mut store = Store::open(&test_dir("store-tag-limit")).unwrap();
        let limit = Limit {
            count: 1,
            bytes: 1 << 20,
        };
        let old = store.add(&text("old"), None, 1, limit).unwrap().unwrap();
        let tag = store.add_tag("工作").unwrap();
        store.set_tagged(tag, old, true).unwrap();
        // Copied again, it still has its tag.
        store.add(&text("old"), None, 2, limit).unwrap();
        assert_eq!(store.entries().unwrap()[0].tags, [tag]);
        assert_eq!(store.usage().unwrap().kept_count, 0);
        store.add(&text("new"), None, 3, limit).unwrap();
        assert_eq!(previews(&store), ["new"]);
        // The tag itself is not gone with its last entry.
        assert_eq!(store.tags().unwrap().len(), 1);
        store.clear().unwrap();
        assert!(previews(&store).is_empty());
    }

    #[test]
    fn two_tags_never_have_the_same_name() {
        let mut store = Store::open(&test_dir("store-tags")).unwrap();
        let id = store.add(&text("a"), None, 1, LIMIT).unwrap().unwrap();
        let (rust, work) = (
            store.add_tag("Rust").unwrap(),
            store.add_tag("工作").unwrap(),
        );
        assert_eq!(store.add_tag("rust").unwrap(), rust);
        assert!(store.rename_tag(work, "RUST").is_err());
        // Only its case changes.
        store.rename_tag(rust, "RUST").unwrap();
        store.rename_tag(work, "生活").unwrap();
        let names = |store: &Store| -> Vec<String> {
            let tags = store.tags().unwrap().into_iter();
            tags.map(|tag| tag.name).collect()
        };
        assert_eq!(names(&store), ["RUST", "生活"]);

        for tag in [work, rust, rust] {
            store.set_tagged(tag, id, true).unwrap();
        }
        assert_eq!(store.entries().unwrap()[0].tags, [rust, work]);
        store.set_tagged(work, id, false).unwrap();
        assert_eq!(store.entries().unwrap()[0].tags, [rust]);
        store.delete_tag(rust).unwrap();
        assert!(store.entries().unwrap()[0].tags.is_empty());
        assert_eq!(names(&store), ["生活"]);
    }

    #[test]
    fn new_tags_get_the_color_that_the_fewest_have() {
        let store = Store::open(&test_dir("store-hues")).unwrap();
        let hues = |store: &Store| -> Vec<Hue> {
            let tags = store.tags().unwrap().into_iter();
            tags.map(|tag| tag.hue).collect()
        };
        let tags = Hue::ALL.map(|hue| store.add_tag(&format!("{hue:?}")).unwrap());
        assert_eq!(hues(&store), Hue::ALL);
        // The color of the one that is gone is free again.
        store.delete_tag(tags[2]).unwrap();
        store.add_tag("next").unwrap();
        assert_eq!(hues(&store).last(), Some(&Hue::Lavender));
        // One that was chosen stays, whatever the tag is called.
        store.set_hue(tags[0], Hue::Mauve).unwrap();
        store.rename_tag(tags[0], "other").unwrap();
        assert_eq!(store.add_tag("OTHER").unwrap(), tags[0]);
        assert_eq!(hues(&store)[0], Hue::Mauve);
        store.add_tag("last").unwrap();
        assert_eq!(hues(&store).last(), Some(&Hue::Sage));

        assert_eq!(Hue::Sage.neighbor(-1), Hue::Mauve);
        assert_eq!(Hue::Mauve.neighbor(1), Hue::Sage);
        for (number, hue) in Hue::ALL.into_iter().enumerate() {
            assert_eq!(hue as usize, number);
        }
    }

    #[test]
    fn pinned_entries_stay_on_top_and_are_kept() {
        let mut store = Store::open(&test_dir("store-pin")).unwrap();
        let limit = Limit {
            count: 1,
            bytes: 1 << 20,
        };
        let add = |store: &mut Store, name: &str, time| {
            store.add(&text(name), None, time, limit).unwrap().unwrap()
        };
        let first = add(&mut store, "a", 1);
        store.set_pinned(first, true, 9).unwrap();
        let second = add(&mut store, "b", 2);
        // The clock was set back meanwhile.
        store.set_pinned(second, true, 5).unwrap();
        add(&mut store, "c", 3);
        add(&mut store, "d", 4);
        assert_eq!(previews(&store), ["b", "a", "d"]);
        assert_eq!(store.usage().unwrap().kept_count, 2);
        // Copied again, it stays where it was pinned.
        add(&mut store, "a", 5);
        assert_eq!(previews(&store), ["b", "a", "d"]);

        store.set_pinned(second, false, 6).unwrap();
        assert_eq!(previews(&store), ["a", "d", "b"]);
        assert!(store.entries().unwrap()[0].pinned);
        store.clear().unwrap();
        assert_eq!(previews(&store), ["a"]);
        store.delete(&[first]).unwrap();
        assert!(store.entries().unwrap().is_empty());
    }

    #[test]
    fn a_pin_outlives_its_entry_when_two_become_one() {
        let mut store = Store::open(&test_dir("store-pin-merge")).unwrap();
        let pinned = store.add(&text("a"), None, 1, LIMIT).unwrap().unwrap();
        let changed = store.add(&text("b"), None, 2, LIMIT).unwrap().unwrap();
        store.set_pinned(pinned, true, 3).unwrap();
        assert!(store.replace(changed, &text("a"), LIMIT).unwrap());
        let entries = store.entries().unwrap();
        assert_eq!((entries.len(), entries[0].id), (1, changed));
        assert!(entries[0].pinned);
    }

    #[test]
    fn whichever_limit_is_reached_first_applies() {
        let mut store = Store::open(&test_dir("store-space")).unwrap();
        let limit = Limit {
            count: 500,
            bytes: 3000,
        };
        for index in 0..4 {
            store
                .add(&text(&index.to_string().repeat(1000)), None, index, limit)
                .unwrap();
        }
        assert_eq!(store.usage().unwrap().count, 2);
        // Too large on its own: not recorded, and nothing else is lost.
        assert_eq!(
            store.add(&text(&"x".repeat(4000)), None, 9, limit).unwrap(),
            None
        );
        assert_eq!(store.usage().unwrap().count, 2);
    }

    /// Text of so many bytes that does not repeat itself in every part.
    fn long(length: usize) -> String {
        let numbers = (0..).flat_map(|number: u32| format!("{number} ").into_bytes());
        String::from_utf8(numbers.take(length).collect()).unwrap()
    }

    fn count(store: &Store, sql: &str) -> i64 {
        store.database.query_row(sql, [], |row| row.get(0)).unwrap()
    }

    #[test]
    fn large_content_is_read_back_from_its_parts() {
        let mut store = Store::open(&test_dir("store-parts")).unwrap();
        let lengths = [PART, PART + 1, 2 * PART, 2 * PART + 5];
        for (length, parts) in lengths.into_iter().zip([0, 2, 2, 3]) {
            let content = long(length);
            let id = store.add(&text(&content), None, 1, LIMIT).unwrap().unwrap();
            assert_eq!(
                count(&store, "SELECT count(*) FROM part"),
                parts,
                "{length}"
            );
            let whole = store.payload(id, Format::Text).unwrap().unwrap();
            assert!(whole == content.as_bytes(), "{length}");
            assert_eq!(store.length(id, Format::Text).unwrap(), Some(length));
            assert_eq!(store.length(id, Format::Html).unwrap(), None);
            let mut first = Vec::new();
            let read = store.read_parts(id, Format::Text, |part, whole| {
                assert_eq!(whole, length);
                first.extend_from_slice(part);
                false
            });
            assert!(read.unwrap() && first == content.as_bytes()[..PART]);
            // The space is what the encrypted data takes.
            let taken = "SELECT (SELECT sum(length(data)) FROM payload)
                             + (SELECT coalesce(sum(length(data)), 0) FROM part)";
            assert_eq!(
                store.usage().unwrap().bytes,
                count(&store, taken),
                "{length}"
            );
            // Something shorter leaves nothing of it behind, and neither does deleting it.
            store.replace(id, &text("short"), LIMIT).unwrap();
            assert_eq!(store.payload(id, Format::Text).unwrap().unwrap(), b"short");
            assert_eq!(count(&store, "SELECT count(*) FROM part"), 0);
            store.replace(id, &text(&content), LIMIT).unwrap();
            store.delete(&[id]).unwrap();
            assert_eq!(count(&store, "SELECT count(*) FROM part"), 0);
        }
        assert!(!store.read_parts(1, Format::Text, |_, _| true).unwrap());
    }

    #[test]
    fn swapped_or_missing_parts_are_rejected() {
        let mut store = Store::open(&test_dir("store-parts-damaged")).unwrap();
        for (damage, time) in [
            "DELETE FROM part WHERE position = 2",
            "DELETE FROM part WHERE position = 0",
            "DELETE FROM part",
            "UPDATE part SET position = position + 1 - 3 * (position = 2) WHERE position <> 1",
            "UPDATE part SET data = (SELECT data FROM part WHERE entry = 1 AND position = 1)
             WHERE position = 1",
        ]
        .into_iter()
        .zip(2..)
        {
            store.clear().unwrap();
            store
                .database
                .execute("DELETE FROM sqlite_sequence", [])
                .unwrap();
            let content = text(&long(2 * PART + 5));
            store.add(&content, None, 1, LIMIT).unwrap();
            let mut other = text("other");
            other.payloads = text(&long(2 * PART + 5)).payloads;
            let id = store.add(&other, None, time, LIMIT).unwrap().unwrap();
            assert!(store.payload(id, Format::Text).unwrap().is_some());
            let damage = store.database.execute(damage, []);
            // Two parts cannot be in the same place in the first place.
            if damage.is_ok() {
                assert!(store.payload(id, Format::Text).is_err(), "{time}");
            }
        }
    }

    #[test]
    fn large_content_of_older_versions_is_readable() {
        let directory = test_dir("store-older");
        let mut store = Store::open(&directory).unwrap();
        let content = long(2 * PART);
        let id = store.add(&text("old"), None, 1, LIMIT).unwrap().unwrap();
        // They wrote everything as one, and did not know parts.
        let sealed = store.key.encrypt(content.as_bytes()).unwrap();
        store
            .database
            .execute("UPDATE payload SET data = ?1", [sealed])
            .unwrap();
        store.database.execute("DROP TABLE part", []).unwrap();
        drop(store);
        let store = Store::open(&directory).unwrap();
        let read = store.payload(id, Format::Text).unwrap().unwrap();
        assert!(read == content.as_bytes());
    }

    #[test]
    fn known_content_is_not_written_again() {
        let mut store = Store::open(&test_dir("store-known")).unwrap();
        let rows = |store: &Store| count(store, "SELECT sum(rowid) FROM payload");
        let id = store.add(&text("a"), None, 1, LIMIT).unwrap();
        let (before, size) = (rows(&store), store.usage().unwrap().bytes);
        assert_eq!(store.add(&text("a"), None, 2, LIMIT).unwrap(), id);
        assert_eq!((rows(&store), store.usage().unwrap().bytes), (before, size));

        // A picture comes without its data if the history has it, and then with its file.
        let mut again = picture("C:\\a.png", "picture");
        let whole = again.payloads.clone();
        again.payloads.drain(..2);
        again.known = vec![Format::Original, Format::Thumbnail];
        assert_eq!(store.add(&again, None, 3, LIMIT).unwrap(), None);
        assert_eq!(store.entries().unwrap().len(), 1);
        let mut first = picture("", "picture");
        first.payloads = whole[..2].to_vec();
        let id = store.add(&first, None, 4, LIMIT).unwrap();
        assert_eq!(store.add(&again, None, 5, LIMIT).unwrap(), id);
        for (format, data) in whole {
            let read = store.payload(id.unwrap(), format).unwrap();
            assert_eq!(read.as_deref(), Some(&data[..]));
        }
        let taken = count(&store, "SELECT sum(length(data)) FROM payload");
        assert_eq!(store.usage().unwrap().bytes, taken);
    }

    #[test]
    fn deleting_returns_disk_space() {
        let dir = test_dir("store-vacuum");
        let mut store = Store::open(&dir).unwrap();
        for index in 0..8 {
            let content = format!("{index}{}", "x".repeat(1 << 20));
            store.add(&text(&content), None, index, LIMIT).unwrap();
        }
        store.clear().unwrap();
        drop(store);
        assert!(std::fs::metadata(dir.join(DATABASE)).unwrap().len() < 1 << 20);
    }

    #[test]
    fn icons_of_sites_are_kept_until_they_are_cleared() {
        let mut store = Store::open(&test_dir("store-sites")).unwrap();
        let icon = |file: Option<&[u8]>, due| SiteIcon {
            file: file.map(<[u8]>::to_vec),
            due,
        };
        assert_eq!(store.site_icon("a.example").unwrap(), None);
        let later = now_ms() + 1000;
        let set = |store: &Store, site, icon| store.set_site_icon(site, &icon, 1 << 20).unwrap();
        set(&store, "a.example", icon(Some(b"old"), later + 1));
        set(&store, "a.example", icon(Some(b"new"), later + 2));
        // A site that does not answer this time keeps its icon.
        set(&store, "a.example", icon(None, later + 3));
        set(&store, "b.example", icon(None, later + 4));
        let known = |store: &Store, site| store.site_icon(site).unwrap();
        assert_eq!(
            known(&store, "a.example"),
            Some(icon(Some(b"new"), later + 3))
        );
        assert_eq!(known(&store, "b.example"), Some(icon(None, later + 4)));
        assert_eq!(store.site_icons().unwrap(), (1, (OVERHEAD + 3) as i64));
        let readable =
            "SELECT count(*) FROM site WHERE instr(hash, 'example') OR instr(icon, 'new')";
        assert_eq!(count(&store, readable), 0);

        // The oldest ones make room for others.
        let most = 10 * (OVERHEAD + 3) as i64;
        for index in 0..12 {
            let icon = icon(Some(b"abc"), later + 10 + index);
            store
                .set_site_icon(&index.to_string(), &icon, most)
                .unwrap();
        }
        assert_eq!(store.site_icons().unwrap(), (10, most));
        assert_eq!(known(&store, "a.example"), None);
        assert!(known(&store, "1").is_none() && known(&store, "2").is_some());
        store.limit_site_icons(most / 2).unwrap();
        assert_eq!(store.site_icons().unwrap(), (5, most / 2));
        store.delete_site_icon("11").unwrap();
        assert_eq!(store.site_icons().unwrap().0, 4);
        store.clear().unwrap();
        assert_eq!(count(&store, "SELECT count(*) FROM site"), 0);
    }

    #[test]
    fn unreadable_history_is_set_aside() {
        let dir = test_dir("store-foreign");
        Store::open(&dir)
            .unwrap()
            .add(&text("old"), None, 1, LIMIT)
            .unwrap();
        std::fs::write(dir.join(KEY), b"not a protected key").unwrap();
        assert!(Store::open(&dir).unwrap().entries().unwrap().is_empty());
        let kept = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .find(|item| item.path().is_dir());
        assert!(kept.unwrap().path().join(DATABASE).exists());
    }

    #[test]
    fn a_history_whose_key_cannot_be_read_for_a_moment_stays() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = test_dir("store-busy-key");
        let mut store = Store::open(&dir).unwrap();
        store.add(&text("kept"), None, 1, LIMIT).unwrap();
        drop(store);
        let options = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(dir.join(KEY))
            .unwrap();
        assert!(Store::open(&dir).is_err());
        drop(options);
        assert_eq!(previews(&Store::open(&dir).unwrap()), ["kept"]);
    }

    #[test]
    fn a_history_without_its_key_is_set_aside() {
        let dir = test_dir("store-lost-key");
        let mut store = Store::open(&dir).unwrap();
        store.add(&text("old"), None, 1, LIMIT).unwrap();
        drop(store);
        std::fs::remove_file(dir.join(KEY)).unwrap();
        let mut store = Store::open(&dir).unwrap();
        store.add(&text("new"), None, 2, LIMIT).unwrap();
        assert_eq!(previews(&store), ["new"]);
        let items = std::fs::read_dir(&dir).unwrap().flatten();
        let mut folders = items.map(|item| item.path()).filter(|path| path.is_dir());
        let folder = folders.next().unwrap();
        assert!(folder.join(DATABASE).exists());
        remove_unreadable(&dir);
        assert!(!folder.exists() && exists(&dir));
    }

    #[test]
    fn what_is_damaged_does_not_hide_the_rest() {
        let mut store = Store::open(&test_dir("store-damaged")).unwrap();
        let source = Some((Path::new("C:\\a.exe"), "A"));
        for (index, content) in ["damaged", "whole"].into_iter().enumerate() {
            let time = index as i64 + 1;
            store.add(&text(content), source, time, LIMIT).unwrap();
        }
        store.add_group("group").unwrap();
        store.add_tag("tag").unwrap();
        for change in [
            "UPDATE entry SET preview = zeroblob(100) WHERE id = 1",
            "UPDATE source SET name = zeroblob(100)",
            "UPDATE category SET name = zeroblob(100)",
            "UPDATE tag SET name = zeroblob(100)",
        ] {
            store.database.execute(change, []).unwrap();
        }
        assert_eq!(previews(&store), ["whole"]);
        let source = store.sources().unwrap().into_values().next().unwrap();
        assert_eq!(source.path, Path::new("C:\\a.exe"));
        assert_eq!(source.name, NAMELESS);
        assert_eq!(store.groups().unwrap()[0].name, NAMELESS);
        assert_eq!(store.tags().unwrap()[0].name, NAMELESS);
    }

    #[test]
    fn history_can_move_to_another_directory() {
        let (from, to) = (test_dir("store-from"), test_dir("store-to").join("new"));
        let mut store = Store::open(&from).unwrap();
        store.add(&text("moved"), None, 1, LIMIT).unwrap();
        store.copy_to(&from, &to).unwrap();
        assert!(store.copy_to(&from, &to).is_err());
        drop(store);
        remove_files(&from);
        assert_eq!(previews(&Store::open(&to).unwrap()), ["moved"]);
    }
}
