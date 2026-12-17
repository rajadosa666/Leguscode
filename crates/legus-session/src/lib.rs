use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Sebuah pesan dalam riwayat percakapan.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredMessage {
    pub id: Option<i64>,
    pub session_id: String,
    pub role: String,
    pub content: String,
    pub created_at: Option<String>,
}

/// Manajemen penyimpanan sesi dan pesan dengan SQLite.
pub struct SessionStore {
    conn: Connection,
}

impl SessionStore {
    /// Buka atau buat database SQLite di jalur yang ditentukan.
    pub fn open(path: &PathBuf) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| {
            format!(
                "Gagal membuka database sesi {:?}",
                path
            )
        })?;
        let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
        let _ = conn.pragma_update(None, "foreign_keys", true);

        // Tabel sesi
        conn.execute(
            "CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                created_at TEXT NOT NULL DEFAULT (datetime('now')),
                updated_at TEXT NOT NULL DEFAULT (datetime('now'))
            )",
            [],
        )?;

        // Tabel pesan
        conn.execute(
            "CREATE TABLE IF NOT EXISTS messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                role TEXT NOT NULL,
                content TEXT NOT NULL,
                created_at TEXT NOT NULL DEFAULT (datetime('now')),
                FOREIGN KEY (session_id) REFERENCES sessions(id)
            )",
            [],
        )?;

        // Tabel titik balik percakapan (hanya pesan, bukan berkas).
        conn.execute(
            "CREATE TABLE IF NOT EXISTS checkpoints (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                message_id INTEGER NOT NULL,
                created_at TEXT NOT NULL DEFAULT (datetime('now')),
                FOREIGN KEY (session_id) REFERENCES sessions(id)
            )",
            [],
        )?;

        // Index untuk pengambilan pesan cepat
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_messages_session_id ON messages(session_id)",
            [],
        )?;

        Ok(Self { conn })
    }

    /// Pastikan sesi dengan ID tertentu sudah ada (buat jika belum).
    pub fn ensure_session(&mut self, session_id: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO sessions (id) VALUES (?1)",
            params![session_id],
        )?;
        Ok(())
    }

    /// Simpan pesan ke sesi.
    pub fn add_message(&mut self, session_id: &str, role: &str, content: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO messages (session_id, role, content) VALUES (?1, ?2, ?3)",
            params![session_id, role, content],
        )?;
        // Perbarui updated_at sesi
        self.conn.execute(
            "UPDATE sessions SET updated_at = datetime('now') WHERE id = ?1",
            params![session_id],
        )?;
        Ok(())
    }

    /// Ambil semua pesan dari sesi, diurutkan secara kronologis.
    pub fn get_messages(&self, session_id: &str) -> Result<Vec<StoredMessage>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, role, content, created_at FROM messages WHERE session_id = ?1 ORDER BY id ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |row| {
            Ok(StoredMessage {
                id: row.get(0)?,
                session_id: row.get(1)?,
                role: row.get(2)?,
                content: row.get(3)?,
                created_at: row.get(4)?,
            })
        })?;
        let mut messages = Vec::new();
        for row in rows {
            messages.push(row?);
        }
        Ok(messages)
    }

    /// Catat titik balik: posisi pesan terakhir sebelum permintaan berikutnya.
    pub fn checkpoint(&mut self, session_id: &str) -> Result<()> {
        // COALESCE menjamin selalu ada satu baris, jadi kegagalan di sini nyata
        // dan tidak boleh dianggap posisi 0.
        let last: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(id), 0) FROM messages WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        )?;
        self.conn.execute(
            "INSERT INTO checkpoints (session_id, message_id) VALUES (?1, ?2)",
            params![session_id, last],
        )?;
        Ok(())
    }

    /// Kembali ke titik balik terakhir: hapus pesan sesudahnya.
    ///
    /// Mengembalikan jumlah pesan yang dihapus, atau None bila belum ada titik.
    pub fn rewind(&mut self, session_id: &str) -> Result<Option<usize>> {
        let row: Option<(i64, i64)> = self
            .conn
            .query_row(
                "SELECT id, message_id FROM checkpoints WHERE session_id = ?1 ORDER BY id DESC LIMIT 1",
                params![session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((checkpoint_id, message_id)) = row else {
            return Ok(None);
        };

        let removed = self.conn.execute(
            "DELETE FROM messages WHERE session_id = ?1 AND id > ?2",
            params![session_id, message_id],
        )?;
        self.conn.execute(
            "DELETE FROM checkpoints WHERE id = ?1",
            params![checkpoint_id],
        )?;
        Ok(Some(removed))
    }

    /// Daftar sesi beserta isi pesan user pertama, dalam satu query.
    pub fn list_sessions_with_preview(&self) -> Result<Vec<(String, String, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT s.id, s.updated_at,
                    (SELECT content FROM messages m
                     WHERE m.session_id = s.id AND m.role = 'user'
                     ORDER BY m.id ASC LIMIT 1)
             FROM sessions s
             ORDER BY s.updated_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            let id: String = row.get(0)?;
            let time: String = row.get(1)?;
            let first: Option<String> = row.get(2)?;
            Ok((id, time, first.unwrap_or_default()))
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Hapus semua pesan dalam sesi (sesi tetap ada).
    pub fn clear_messages(&mut self, session_id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM messages WHERE session_id = ?1",
            params![session_id],
        )?;
        self.conn.execute(
            "DELETE FROM checkpoints WHERE session_id = ?1",
            params![session_id],
        )?;
        Ok(())
    }

    /// Daftar semua sesi, terbaru lebih dulu.
    pub fn list_sessions(&self) -> Result<Vec<(String, String)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, updated_at FROM sessions ORDER BY updated_at DESC")?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Jumlah pesan dalam satu sesi.
    pub fn message_count(&self, session_id: &str) -> Result<i64> {
        let count = self.conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE session_id = ?1",
            params![session_id],
            |row| row.get(0),
        )?;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_db_path() -> PathBuf {
        PathBuf::from(format!(
            "legus_test_{}.db",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn test_open_and_ensure_session() {
        let path = temp_db_path();
        let mut store = SessionStore::open(&path).unwrap();
        store.ensure_session("sesi-1").unwrap();
        assert!(store.get_messages("sesi-1").unwrap().is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_checkpoint_and_rewind() {
        let path = temp_db_path();
        let mut store = SessionStore::open(&path).unwrap();
        store.ensure_session("s").unwrap();
        store.add_message("s", "user", "awal").unwrap();

        store.checkpoint("s").unwrap();
        store.add_message("s", "assistant", "jawaban").unwrap();
        store.add_message("s", "user", "lanjut").unwrap();
        assert_eq!(store.get_messages("s").unwrap().len(), 3);

        let removed = store.rewind("s").unwrap();
        assert_eq!(removed, Some(2));
        let left = store.get_messages("s").unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].content, "awal");

        // Titik sudah terpakai, rewind berikutnya tidak ada.
        assert_eq!(store.rewind("s").unwrap(), None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_clear_messages_keeps_session() {
        let path = temp_db_path();
        let mut store = SessionStore::open(&path).unwrap();
        store.ensure_session("s").unwrap();
        store.add_message("s", "user", "hai").unwrap();
        store.clear_messages("s").unwrap();
        assert!(store.get_messages("s").unwrap().is_empty());
        assert_eq!(store.list_sessions().unwrap().len(), 1);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_add_and_get_messages() {
        let path = temp_db_path();
        let mut store = SessionStore::open(&path).unwrap();
        store.ensure_session("sesi-2").unwrap();
        store
            .add_message("sesi-2", "user", "halo")
            .unwrap();
        store
            .add_message("sesi-2", "assistant", "hai juga")
            .unwrap();
        let msgs = store.get_messages("sesi-2").unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "user");
        assert_eq!(msgs[0].content, "halo");
        assert_eq!(msgs[1].role, "assistant");
        assert_eq!(msgs[1].content, "hai juga");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_message_count() {
        let path = temp_db_path();
        let mut store = SessionStore::open(&path).unwrap();
        store.ensure_session("c").unwrap();
        store.add_message("c", "user", "a").unwrap();
        store.add_message("c", "assistant", "b").unwrap();
        assert_eq!(store.message_count("c").unwrap(), 2);
        store.clear_messages("c").unwrap();
        assert_eq!(store.message_count("c").unwrap(), 0);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn test_list_sessions_with_preview() {
        let path = temp_db_path();
        let mut store = SessionStore::open(&path).unwrap();
        store.ensure_session("p").unwrap();
        store.add_message("p", "assistant", "awal").unwrap();
        store.add_message("p", "user", "halo\ndunia").unwrap();

        let rows = store.list_sessions_with_preview().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "p");
        assert!(rows[0].2.starts_with("halo"), "judul dari pesan user pertama");

        let _ = std::fs::remove_file(&path);
    }
}


