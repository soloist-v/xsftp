mod schema;

use std::collections::{HashMap, HashSet};
use std::path::Path;

use diesel::connection::SimpleConnection;
use diesel::prelude::*;
use diesel::sqlite::SqliteConnection;
use diesel_async::pooled_connection::bb8::{Pool, PooledConnection};
use diesel_async::pooled_connection::AsyncDieselConnectionManager;
use diesel_async::sync_connection_wrapper::SyncConnectionWrapper;
use diesel_async::{AsyncConnection, RunQueryDsl};
use diesel_migrations::{embed_migrations, EmbeddedMigrations, MigrationHarness};

use crate::error::{Error, Result};
use crate::model::{
    local_first, task_is_finished, HostKeyInfo, NewSession, NewTask, Session, Settings, TabModel, Theme, ThemeTokens, WindowModel,
    AUTH_NONE, DEFAULT_THEME_ID, LOCAL_SESSION_ID, PROTOCOL_LOCAL, TASK_AWAITING, TASK_AWAITING_LEGACY, TASK_PAUSED,
    TASK_CANCELLED, TASK_QUEUED, TASK_RUNNING,
};
use schema::{known_hosts, sessions, settings, tabs, themes, transfer_tasks, windows};

const MIGRATIONS: EmbeddedMigrations = embed_migrations!("../../migrations");

type AsyncSqlite = SyncConnectionWrapper<SqliteConnection>;
type DbPool = Pool<AsyncSqlite>;

#[derive(Clone)]
pub struct Db {
    pool: DbPool,
}

#[derive(Debug, Clone, Queryable, Selectable, Insertable)]
#[diesel(table_name = sessions)]
struct SessionRow {
    id: String,
    name: String,
    protocol: String,
    host: Option<String>,
    port: Option<i32>,
    username: Option<String>,
    auth_kind: String,
    key_path: Option<String>,
    keyring_id: Option<String>,
    secret_blob: Option<String>,
    ftp_passive: i32,
    ftp_explicit_tls: i32,
    home_dir: String,
    created_at: String,
    updated_at: String,
    sort_order: i32,
}

#[derive(Debug, Clone, Queryable, Selectable, Insertable)]
#[diesel(table_name = known_hosts)]
struct KnownHostRow {
    host: String,
    port: i32,
    key_type: String,
    fingerprint: String,
    public_key: String,
}

#[derive(Debug, Clone, Queryable, Selectable, Insertable)]
#[diesel(table_name = themes)]
struct ThemeRow {
    id: String,
    name: String,
    builtin: i32,
    tokens: String,
}

#[derive(Debug, Clone, Queryable, Selectable, Insertable)]
#[diesel(table_name = settings)]
struct SettingRow {
    key: String,
    value: String,
}

#[derive(Debug, Clone, Queryable, Selectable, Insertable)]
#[diesel(table_name = windows)]
struct WindowRow {
    id: String,
    pos_x: Option<i32>,
    pos_y: Option<i32>,
    width: Option<i32>,
    height: Option<i32>,
    sort_index: i32,
}

#[derive(Debug, Clone, Queryable, Selectable, Insertable)]
#[diesel(table_name = tabs)]
struct TabRow {
    id: String,
    window_id: String,
    kind: String,
    session_id: Option<String>,
    path: Option<String>,
    sort_index: i32,
    active: i32,
    pane: String,
}

#[derive(Debug, Clone, Queryable, Selectable, Insertable)]
#[diesel(table_name = transfer_tasks)]
struct TaskRow {
    id: String,
    parent_id: Option<String>,
    op: String,
    source_session_id: String,
    source_name: String,
    source_path: String,
    dest_session_id: String,
    dest_name: String,
    dest_path: String,
    is_dir: i32,
    total_bytes: Option<i64>,
    cached_bytes: i64,
    written_bytes: i64,
    cache_path: Option<String>,
    status: String,
    error: Option<String>,
    created_at: String,
    updated_at: String,
    payload: Option<String>,
}

#[derive(Clone, Debug)]
pub struct TaskRecord {
    pub id: String,
    pub parent_id: Option<String>,
    pub op: String,
    pub source_session_id: String,
    pub source_name: String,
    pub source_path: String,
    pub dest_session_id: String,
    pub dest_name: String,
    pub dest_path: String,
    pub is_dir: bool,
    pub total_bytes: Option<u64>,
    pub cached_bytes: u64,
    pub written_bytes: u64,
    pub cache_path: Option<String>,
    pub status: String,
    pub error: Option<String>,
    /// Operation parameters, or persistent staging metadata for a file overwrite.
    pub payload: Option<String>,
}

impl Db {
    pub async fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let path_str = path.to_string_lossy().into_owned();
        migrate(&path_str)?;
        let manager = AsyncDieselConnectionManager::<AsyncSqlite>::new(&path_str);
        let pool = Pool::builder()
            .max_size(4)
            .build(manager)
            .await
            .map_err(|err| Error::Db(err.to_string()))?;
        let db = Self { pool };
        db.seed().await?;
        Ok(db)
    }

    async fn conn(&self) -> Result<PooledConnection<'_, AsyncSqlite>> {
        let mut conn = self
            .pool
            .get()
            .await
            .map_err(|err| Error::Db(err.to_string()))?;
        diesel::sql_query("PRAGMA foreign_keys = ON")
            .execute(&mut conn)
            .await?;
        diesel::sql_query("PRAGMA busy_timeout = 5000")
            .execute(&mut conn)
            .await?;
        Ok(conn)
    }

    async fn seed(&self) -> Result<()> {
        if self.session(LOCAL_SESSION_ID).await.is_err() {
            let stamp = now();
            let row = SessionRow {
                id: LOCAL_SESSION_ID.into(),
                name: "本地".into(),
                protocol: PROTOCOL_LOCAL.into(),
                host: None,
                port: None,
                username: None,
                auth_kind: AUTH_NONE.into(),
                key_path: None,
                keyring_id: None,
                secret_blob: None,
                ftp_passive: 1,
                ftp_explicit_tls: 0,
                home_dir: "~".into(),
                created_at: stamp.clone(),
                updated_at: stamp,
                sort_order: 0,
            };
            let mut conn = self.conn().await?;
            diesel::insert_into(sessions::table)
                .values(&row)
                .execute(&mut conn)
                .await?;
        }
        for theme in [
            Theme {
                id: "light".into(),
                name: "浅色".into(),
                builtin: true,
                tokens: ThemeTokens::light(),
            },
            Theme {
                id: "dark".into(),
                name: "深色".into(),
                builtin: true,
                tokens: ThemeTokens::dark(),
            },
        ] {
            if self.theme(&theme.id).await.is_err() {
                self.insert_theme(&theme).await?;
            }
        }
        let current_theme = self.get_setting("theme_id").await?;
        if current_theme.is_none() {
            self.set_setting("theme_id", DEFAULT_THEME_ID).await?;
            self.set_setting("concurrent_transfers", "3").await?;
            self.set_setting("confirm_delete", "1").await?;
            self.set_setting("auto_resume", "1").await?;
            self.set_setting("temp_cleanup_days", "7").await?;
        }
        Ok(())
    }

    pub async fn list_sessions(&self) -> Result<Vec<Session>> {
        let mut conn = self.conn().await?;
        let rows = sessions::table
            .order((sessions::sort_order.asc(), sessions::name.asc(), sessions::id.asc()))
            .select(SessionRow::as_select())
            .load::<SessionRow>(&mut conn)
            .await?;
        let mut list: Vec<Session> = rows.into_iter().map(SessionRow::into_session).collect();
        local_first(&mut list);
        Ok(list)
    }

    pub async fn session(&self, id: &str) -> Result<Session> {
        let mut conn = self.conn().await?;
        let row = sessions::table
            .filter(sessions::id.eq(id))
            .select(SessionRow::as_select())
            .first::<SessionRow>(&mut conn)
            .await?;
        Ok(row.into_session())
    }

    pub async fn insert_session(&self, id: &str, new: &NewSession, secret: Option<(Option<String>, Option<String>)>) -> Result<()> {
        let stamp = now();
        let (keyring_id, secret_blob) = match secret {
            Some((id, blob)) => (id, blob),
            None => (None, None),
        };
        let mut conn = self.conn().await?;
        let last: Option<i32> = sessions::table
            .select(diesel::dsl::max(sessions::sort_order))
            .first(&mut conn)
            .await?;
        let row = SessionRow {
            id: id.to_string(),
            name: new.name.clone(),
            protocol: new.protocol.clone(),
            host: new.host.clone(),
            port: new.port.map(i32::from),
            username: new.username.clone(),
            auth_kind: new.auth_kind.clone(),
            key_path: new.key_path.clone(),
            keyring_id,
            secret_blob,
            ftp_passive: i32::from(new.ftp_passive),
            ftp_explicit_tls: i32::from(new.ftp_explicit_tls),
            home_dir: normalized_home(&new.home_dir),
            created_at: stamp.clone(),
            updated_at: stamp,
            sort_order: last.map_or(0, |last| last.saturating_add(1)),
        };
        diesel::insert_into(sessions::table)
            .values(&row)
            .execute(&mut conn)
            .await?;
        Ok(())
    }

    pub async fn update_session(&self, id: &str, new: &NewSession, secret: Option<(Option<String>, Option<String>)>) -> Result<()> {
        let mut conn = self.conn().await?;
        diesel::update(sessions::table.filter(sessions::id.eq(id)))
            .set((
                sessions::name.eq(&new.name),
                sessions::protocol.eq(&new.protocol),
                sessions::host.eq(&new.host),
                sessions::port.eq(new.port.map(i32::from)),
                sessions::username.eq(&new.username),
                sessions::auth_kind.eq(&new.auth_kind),
                sessions::key_path.eq(&new.key_path),
                sessions::ftp_passive.eq(i32::from(new.ftp_passive)),
                sessions::ftp_explicit_tls.eq(i32::from(new.ftp_explicit_tls)),
                sessions::home_dir.eq(normalized_home(&new.home_dir)),
                sessions::updated_at.eq(now()),
            ))
            .execute(&mut conn)
            .await?;
        if let Some((keyring_id, secret_blob)) = secret {
            diesel::update(sessions::table.filter(sessions::id.eq(id)))
                .set((
                    sessions::keyring_id.eq(keyring_id),
                    sessions::secret_blob.eq(secret_blob),
                ))
                .execute(&mut conn)
                .await?;
        }
        Ok(())
    }

    pub async fn update_session_home(&self, id: &str, home: &str) -> Result<()> {
        let mut conn = self.conn().await?;
        diesel::update(sessions::table.filter(sessions::id.eq(id)))
            .set((sessions::home_dir.eq(normalized_home(home)), sessions::updated_at.eq(now())))
            .execute(&mut conn)
            .await?;
        Ok(())
    }

    /// Stores `ids` as the new session order, all or nothing.
    pub async fn reorder_sessions(&self, ids: &[String]) -> Result<()> {
        let mut conn = self.conn().await?;
        conn.transaction::<_, Error, _>(async |conn| {
            for (index, id) in ids.iter().enumerate() {
                diesel::update(sessions::table.filter(sessions::id.eq(id)))
                    .set(sessions::sort_order.eq(i32::try_from(index).unwrap_or(i32::MAX)))
                    .execute(conn)
                    .await?;
            }
            Ok(())
        })
        .await
    }

    pub async fn delete_session(&self, id: &str) -> Result<()> {
        let mut conn = self.conn().await?;
        diesel::delete(sessions::table.filter(sessions::id.eq(id)))
            .execute(&mut conn)
            .await?;
        Ok(())
    }

    pub async fn known_host(&self, host: &str, port: u16) -> Result<Option<HostKeyInfo>> {
        let mut conn = self.conn().await?;
        let row = known_hosts::table
            .filter(known_hosts::host.eq(host).and(known_hosts::port.eq(i32::from(port))))
            .select(KnownHostRow::as_select())
            .first::<KnownHostRow>(&mut conn)
            .await;
        match row {
            Ok(row) => Ok(Some(HostKeyInfo {
                host: row.host,
                port: u16::try_from(row.port).unwrap_or(port),
                key_type: row.key_type,
                fingerprint: row.fingerprint,
                public_key: row.public_key,
            })),
            Err(diesel::result::Error::NotFound) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    pub async fn save_known_host(&self, info: &HostKeyInfo) -> Result<()> {
        let mut conn = self.conn().await?;
        diesel::delete(
            known_hosts::table.filter(
                known_hosts::host
                    .eq(&info.host)
                    .and(known_hosts::port.eq(i32::from(info.port)))
                    .and(known_hosts::key_type.eq(&info.key_type)),
            ),
        )
        .execute(&mut conn)
        .await?;
        let row = KnownHostRow {
            host: info.host.clone(),
            port: i32::from(info.port),
            key_type: info.key_type.clone(),
            fingerprint: info.fingerprint.clone(),
            public_key: info.public_key.clone(),
        };
        diesel::insert_into(known_hosts::table)
            .values(&row)
            .execute(&mut conn)
            .await?;
        Ok(())
    }

    pub async fn list_themes(&self) -> Result<Vec<Theme>> {
        let mut conn = self.conn().await?;
        let rows = themes::table
            .order(themes::name.asc())
            .select(ThemeRow::as_select())
            .load::<ThemeRow>(&mut conn)
            .await?;
        rows.into_iter().map(ThemeRow::into_theme).collect()
    }

    pub async fn theme(&self, id: &str) -> Result<Theme> {
        let mut conn = self.conn().await?;
        let row = themes::table
            .filter(themes::id.eq(id))
            .select(ThemeRow::as_select())
            .first::<ThemeRow>(&mut conn)
            .await?;
        row.into_theme()
    }

    pub async fn insert_theme(&self, theme: &Theme) -> Result<()> {
        let row = ThemeRow {
            id: theme.id.clone(),
            name: theme.name.clone(),
            builtin: i32::from(theme.builtin),
            tokens: serde_json::to_string(&theme.tokens).map_err(|err| Error::message(err.to_string()))?,
        };
        let mut conn = self.conn().await?;
        diesel::insert_into(themes::table)
            .values(&row)
            .execute(&mut conn)
            .await?;
        Ok(())
    }

    pub async fn update_theme(&self, theme: &Theme) -> Result<()> {
        let tokens = serde_json::to_string(&theme.tokens).map_err(|err| Error::message(err.to_string()))?;
        let mut conn = self.conn().await?;
        diesel::update(themes::table.filter(themes::id.eq(&theme.id)))
            .set((themes::name.eq(&theme.name), themes::tokens.eq(tokens)))
            .execute(&mut conn)
            .await?;
        Ok(())
    }

    pub async fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let mut conn = self.conn().await?;
        let row = settings::table
            .filter(settings::key.eq(key))
            .select(SettingRow::as_select())
            .first::<SettingRow>(&mut conn)
            .await;
        match row {
            Ok(row) => Ok(Some(row.value)),
            Err(diesel::result::Error::NotFound) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    pub async fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let mut conn = self.conn().await?;
        diesel::delete(settings::table.filter(settings::key.eq(key)))
            .execute(&mut conn)
            .await?;
        diesel::insert_into(settings::table)
            .values(SettingRow {
                key: key.to_string(),
                value: value.to_string(),
            })
            .execute(&mut conn)
            .await?;
        Ok(())
    }

    pub async fn load_settings(&self) -> Result<Settings> {
        let language = self
            .get_setting("language")
            .await?
            .unwrap_or_else(|| "system".into());
        let theme_id = self
            .get_setting("theme_id")
            .await?
            .unwrap_or_else(|| DEFAULT_THEME_ID.into());
        let concurrent_transfers = self
            .get_setting("concurrent_transfers")
            .await?
            .and_then(|v| v.parse().ok())
            .unwrap_or(3);
        let confirm_delete = self
            .get_setting("confirm_delete")
            .await?
            .map(|v| v != "0")
            .unwrap_or(true);
        let auto_resume = self
            .get_setting("auto_resume")
            .await?
            .map(|v| v != "0")
            .unwrap_or(true);
        let temp_cleanup_days = self
            .get_setting("temp_cleanup_days")
            .await?
            .and_then(|v| v.parse().ok())
            .unwrap_or(7);
        Ok(Settings {
            language,
            theme_id,
            concurrent_transfers,
            confirm_delete,
            auto_resume,
            temp_cleanup_days,
        })
    }

    pub async fn list_windows(&self) -> Result<Vec<WindowModel>> {
        let mut conn = self.conn().await?;
        let rows = windows::table
            .order(windows::sort_index.asc())
            .select(WindowRow::as_select())
            .load::<WindowRow>(&mut conn)
            .await?;
        let tab_rows = tabs::table
            .order(tabs::sort_index.asc())
            .select(TabRow::as_select())
            .load::<TabRow>(&mut conn)
            .await?;
        Ok(rows
            .into_iter()
            .map(|row| WindowModel {
                id: row.id.clone(),
                pos_x: row.pos_x,
                pos_y: row.pos_y,
                width: row.width,
                height: row.height,
                sort_index: row.sort_index,
                tabs: tab_rows
                    .iter()
                    .filter(|tab| tab.window_id == row.id)
                    .map(TabRow::to_model)
                    .collect(),
            })
            .collect())
    }

    pub async fn insert_window(&self, window: &WindowModel) -> Result<()> {
        let mut conn = self.conn().await?;
        diesel::insert_into(windows::table)
            .values(WindowRow {
                id: window.id.clone(),
                pos_x: window.pos_x,
                pos_y: window.pos_y,
                width: window.width,
                height: window.height,
                sort_index: window.sort_index,
            })
            .execute(&mut conn)
            .await?;
        for tab in &window.tabs {
            diesel::insert_into(tabs::table)
                .values(TabRow::from_model(tab))
                .execute(&mut conn)
                .await?;
        }
        Ok(())
    }

    pub async fn delete_window(&self, id: &str) -> Result<()> {
        let mut conn = self.conn().await?;
        diesel::delete(tabs::table.filter(tabs::window_id.eq(id)))
            .execute(&mut conn)
            .await?;
        diesel::delete(windows::table.filter(windows::id.eq(id)))
            .execute(&mut conn)
            .await?;
        Ok(())
    }

    pub async fn replace_tabs(&self, window_id: &str, models: &[TabModel]) -> Result<()> {
        let mut conn = self.conn().await?;
        diesel::sql_query("BEGIN IMMEDIATE")
            .execute(&mut conn)
            .await?;
        let result: Result<()> = async {
            diesel::delete(tabs::table.filter(tabs::window_id.eq(window_id)))
                .execute(&mut conn)
                .await?;
            for tab in models {
                diesel::insert_into(tabs::table)
                    .values(TabRow::from_model(tab))
                    .execute(&mut conn)
                    .await?;
            }
            Ok(())
        }
        .await;
        match result {
            Ok(()) => {
                diesel::sql_query("COMMIT").execute(&mut conn).await?;
                Ok(())
            }
            Err(err) => {
                let _ = diesel::sql_query("ROLLBACK").execute(&mut conn).await;
                Err(err)
            }
        }
    }

    pub async fn insert_task(&self, task: &NewTask) -> Result<String> {
        let id = uuid::Uuid::new_v4().to_string();
        self.insert_task_with_id(&id, task).await?;
        Ok(id)
    }

    pub(crate) async fn insert_task_with_id(&self, id: &str, task: &NewTask) -> Result<()> {
        let stamp = now();
        let row = TaskRow {
            id: id.to_string(),
            parent_id: task.parent_id.clone(),
            op: task.op.clone(),
            source_session_id: task.source_session_id.clone(),
            source_name: task.source_name.clone(),
            source_path: task.source_path.clone(),
            dest_session_id: task.dest_session_id.clone(),
            dest_name: task.dest_name.clone(),
            dest_path: task.dest_path.clone(),
            is_dir: i32::from(task.is_dir),
            total_bytes: task.total_bytes.map(as_i64),
            cached_bytes: 0,
            written_bytes: 0,
            cache_path: task.cache_path.clone(),
            status: TASK_QUEUED.into(),
            error: None,
            created_at: stamp.clone(),
            updated_at: stamp,
            payload: task.payload.clone(),
        };
        let mut conn = self.conn().await?;
        diesel::insert_into(transfer_tasks::table)
            .values(&row)
            .execute(&mut conn)
            .await?;
        Ok(())
    }

    pub async fn list_tasks(&self) -> Result<Vec<TaskRecord>> {
        let mut conn = self.conn().await?;
        let rows = transfer_tasks::table
            .order(transfer_tasks::created_at.asc())
            .select(TaskRow::as_select())
            .load::<TaskRow>(&mut conn)
            .await?;
        Ok(rows.into_iter().map(TaskRow::into_record).collect())
    }

    pub async fn task(&self, id: &str) -> Result<TaskRecord> {
        let mut conn = self.conn().await?;
        let row = transfer_tasks::table
            .filter(transfer_tasks::id.eq(id))
            .select(TaskRow::as_select())
            .first::<TaskRow>(&mut conn)
            .await?;
        Ok(row.into_record())
    }

    pub async fn child_tasks(&self, parent_id: &str) -> Result<Vec<TaskRecord>> {
        let mut conn = self.conn().await?;
        let rows = transfer_tasks::table
            .filter(transfer_tasks::parent_id.eq(parent_id))
            .order(transfer_tasks::created_at.asc())
            .select(TaskRow::as_select())
            .load::<TaskRow>(&mut conn)
            .await?;
        Ok(rows.into_iter().map(TaskRow::into_record).collect())
    }

    pub async fn claim_next(&self) -> Result<Option<TaskRecord>> {
        let mut conn = self.conn().await?;
        diesel::sql_query("BEGIN IMMEDIATE")
            .execute(&mut conn)
            .await?;
        let result = async {
            let row = transfer_tasks::table
                .filter(transfer_tasks::status.eq(TASK_QUEUED))
                .order(transfer_tasks::created_at.asc())
                .select(TaskRow::as_select())
                .first::<TaskRow>(&mut conn)
                .await;
            let row = match row {
                Ok(row) => row,
                Err(diesel::result::Error::NotFound) => return Ok(None),
                Err(err) => return Err(Error::from(err)),
            };
            let updated = diesel::update(
                transfer_tasks::table.filter(
                    transfer_tasks::id
                        .eq(&row.id)
                        .and(transfer_tasks::status.eq(TASK_QUEUED)),
                ),
            )
            .set((
                transfer_tasks::status.eq(TASK_RUNNING),
                transfer_tasks::updated_at.eq(now()),
            ))
            .execute(&mut conn)
            .await?;
            if updated == 0 {
                Ok(None)
            } else {
                Ok(Some(row.into_record()))
            }
        }
        .await;
        match result {
            Ok(value) => {
                diesel::sql_query("COMMIT").execute(&mut conn).await?;
                Ok(value)
            }
            Err(err) => {
                let _ = diesel::sql_query("ROLLBACK").execute(&mut conn).await;
                Err(err)
            }
        }
    }

    pub async fn set_task_status(&self, id: &str, status: &str, error: Option<&str>) -> Result<()> {
        let mut conn = self.conn().await?;
        diesel::update(transfer_tasks::table.filter(transfer_tasks::id.eq(id)))
            .set((
                transfer_tasks::status.eq(status),
                transfer_tasks::error.eq(error.map(str::to_string)),
                transfer_tasks::updated_at.eq(now()),
            ))
            .execute(&mut conn)
            .await?;
        Ok(())
    }

    pub async fn cancel_pending_task(&self, id: &str) -> Result<()> {
        let mut conn = self.conn().await?;
        diesel::update(transfer_tasks::table.filter(
            transfer_tasks::id.eq(id)
                .and(transfer_tasks::status.eq_any([TASK_QUEUED, TASK_PAUSED])),
        ))
        .set((
            transfer_tasks::status.eq(TASK_CANCELLED),
            transfer_tasks::error.eq(None::<String>),
            transfer_tasks::updated_at.eq(now()),
        ))
        .execute(&mut conn).await?;
        Ok(())
    }

    pub async fn set_task_progress(
        &self,
        id: &str,
        cached: u64,
        written: u64,
        total: Option<u64>,
    ) -> Result<()> {
        let mut conn = self.conn().await?;
        diesel::update(transfer_tasks::table.filter(transfer_tasks::id.eq(id)))
            .set((
                transfer_tasks::cached_bytes.eq(as_i64(cached)),
                transfer_tasks::written_bytes.eq(as_i64(written)),
                transfer_tasks::total_bytes.eq(total.map(as_i64)),
                transfer_tasks::updated_at.eq(now()),
            ))
            .execute(&mut conn)
            .await?;
        Ok(())
    }

    pub async fn set_task_dest(&self, id: &str, dest_path: &str, cache_path: Option<&str>) -> Result<()> {
        let mut conn = self.conn().await?;
        diesel::update(transfer_tasks::table.filter(transfer_tasks::id.eq(id)))
            .set((
                transfer_tasks::dest_path.eq(dest_path),
                transfer_tasks::cache_path.eq(cache_path.map(str::to_string)),
                transfer_tasks::updated_at.eq(now()),
            ))
            .execute(&mut conn)
            .await?;
        Ok(())
    }

    pub async fn set_task_cache(&self, id: &str, cache_path: &str) -> Result<()> {
        let mut conn = self.conn().await?;
        diesel::update(transfer_tasks::table.filter(transfer_tasks::id.eq(id)))
            .set((
                transfer_tasks::cache_path.eq(cache_path),
                transfer_tasks::updated_at.eq(now()),
            ))
            .execute(&mut conn)
            .await?;
        Ok(())
    }

    pub(crate) async fn set_task_payload(&self, id: &str, payload: &str) -> Result<()> {
        let mut conn = self.conn().await?;
        let changed = diesel::update(transfer_tasks::table.filter(transfer_tasks::id.eq(id)))
            .set((
                transfer_tasks::payload.eq(payload),
                transfer_tasks::updated_at.eq(now()),
            ))
            .execute(&mut conn).await?;
        if changed == 0 {
            return Err(Error::NotFound(id.into()));
        }
        Ok(())
    }

    pub async fn requeue_interrupted(&self, auto_resume: bool) -> Result<()> {
        let mut conn = self.conn().await?;
        let next = if auto_resume { TASK_QUEUED } else { TASK_PAUSED };
        diesel::update(transfer_tasks::table.filter(transfer_tasks::status.eq(TASK_RUNNING)))
            .set((
                transfer_tasks::status.eq(next),
                transfer_tasks::updated_at.eq(now()),
            ))
            .execute(&mut conn)
            .await?;
        // A question cannot outlive the process that asked it: ask again after restart.
        diesel::update(
            transfer_tasks::table
                .filter(transfer_tasks::status.eq_any([TASK_AWAITING, TASK_AWAITING_LEGACY])),
        )
            .set((
                transfer_tasks::status.eq(TASK_QUEUED),
                transfer_tasks::updated_at.eq(now()),
            ))
            .execute(&mut conn)
            .await?;
        Ok(())
    }

    pub async fn delete_task(&self, id: &str) -> Result<()> {
        let mut conn = self.conn().await?;
        diesel::delete(transfer_tasks::table.filter(transfer_tasks::id.eq(id)))
            .execute(&mut conn)
            .await?;
        Ok(())
    }

    pub async fn delete_tasks(&self, ids: &[String]) -> Result<()> {
        let mut conn = self.conn().await?;
        for batch in ids.chunks(500) {
            diesel::delete(transfer_tasks::table.filter(transfer_tasks::id.eq_any(batch)))
                .execute(&mut conn)
                .await?;
        }
        Ok(())
    }

    /// Selects and deletes finished task trees atomically. A retry or a second
    /// clear cannot change which rows this operation removes halfway through.
    pub async fn take_finished_tasks(&self) -> Result<Vec<TaskRecord>> {
        self.conn().await?.spawn_blocking(|conn| {
            conn.immediate_transaction::<_, diesel::result::Error, _>(|conn| {
                let query = transfer_tasks::table
                    .order(transfer_tasks::created_at.asc())
                    .select(TaskRow::as_select());
                let tasks: Vec<_> = diesel::RunQueryDsl::load::<TaskRow>(query, conn)?
                    .into_iter().map(TaskRow::into_record).collect();
                let doomed: HashSet<_> = clearable_ids(&tasks).into_iter().collect();
                let removed: Vec<_> = tasks.into_iter().filter(|task| doomed.contains(&task.id)).collect();
                let ids: Vec<_> = removed.iter().map(|task| task.id.as_str()).collect();
                for batch in ids.chunks(500) {
                    let delete = diesel::delete(transfer_tasks::table.filter(transfer_tasks::id.eq_any(batch)));
                    diesel::RunQueryDsl::execute(delete, conn)?;
                }
                Ok(removed)
            })
        }).await.map_err(Error::from)
    }

    pub async fn count_running(&self) -> Result<i64> {
        let mut conn = self.conn().await?;
        let count: i64 = transfer_tasks::table
            .filter(transfer_tasks::status.eq(TASK_RUNNING))
            .count()
            .get_result(&mut conn)
            .await?;
        Ok(count)
    }
}

/// An unfinished directory transfer still needs its descendants' results. Keep
/// the whole tree, including finished parents/siblings, until every task settles.
pub(crate) fn clearable_ids(tasks: &[TaskRecord]) -> Vec<String> {
    let mut neighbors: HashMap<&str, Vec<&str>> = HashMap::new();
    for task in tasks {
        if let Some(parent) = task.parent_id.as_deref() {
            neighbors.entry(parent).or_default().push(&task.id);
            neighbors.entry(&task.id).or_default().push(parent);
        }
    }
    let mut pending: Vec<_> = tasks.iter().filter(|task| !task_is_finished(&task.status))
        .map(|task| task.id.as_str()).collect();
    let mut retained = HashSet::new();
    while let Some(id) = pending.pop() {
        if retained.insert(id) {
            if let Some(related) = neighbors.get(id) { pending.extend(related.iter().copied()); }
        }
    }
    tasks.iter().filter(|task| task_is_finished(&task.status) && !retained.contains(task.id.as_str()))
        .map(|task| task.id.clone()).collect()
}

impl SessionRow {
    fn into_session(self) -> Session {
        Session {
            id: self.id,
            name: self.name,
            protocol: self.protocol,
            host: self.host,
            port: self.port.and_then(|port| u16::try_from(port).ok()),
            username: self.username,
            auth_kind: self.auth_kind,
            key_path: self.key_path,
            keyring_id: self.keyring_id,
            secret_blob: self.secret_blob,
            ftp_passive: self.ftp_passive != 0,
            ftp_explicit_tls: self.ftp_explicit_tls != 0,
            home_dir: self.home_dir,
        }
    }
}

impl ThemeRow {
    fn into_theme(self) -> Result<Theme> {
        let tokens = serde_json::from_str(&self.tokens).unwrap_or_else(|_| ThemeTokens::dark());
        Ok(Theme {
            id: self.id,
            name: self.name,
            builtin: self.builtin != 0,
            tokens,
        })
    }
}

impl TabRow {
    fn to_model(&self) -> TabModel {
        TabModel {
            id: self.id.clone(),
            window_id: self.window_id.clone(),
            kind: self.kind.clone(),
            session_id: self.session_id.clone(),
            path: self.path.clone(),
            sort_index: self.sort_index,
            active: self.active != 0,
            pane: crate::model::normalize_pane(&self.pane),
        }
    }

    fn from_model(tab: &TabModel) -> Self {
        Self {
            id: tab.id.clone(),
            window_id: tab.window_id.clone(),
            kind: tab.kind.clone(),
            session_id: tab.session_id.clone(),
            path: tab.path.clone(),
            sort_index: tab.sort_index,
            active: i32::from(tab.active),
            pane: crate::model::normalize_pane(&tab.pane),
        }
    }
}

impl TaskRow {
    fn into_record(self) -> TaskRecord {
        TaskRecord {
            id: self.id,
            parent_id: self.parent_id,
            op: self.op,
            source_session_id: self.source_session_id,
            source_name: self.source_name,
            source_path: self.source_path,
            dest_session_id: self.dest_session_id,
            dest_name: self.dest_name,
            dest_path: self.dest_path,
            is_dir: self.is_dir != 0,
            total_bytes: self.total_bytes.map(as_u64),
            cached_bytes: as_u64(self.cached_bytes),
            written_bytes: as_u64(self.written_bytes),
            cache_path: self.cache_path,
            status: self.status,
            error: self.error,
            payload: self.payload,
        }
    }
}

fn migrate(path: &str) -> Result<()> {
    let mut conn = SqliteConnection::establish(path).map_err(|err| Error::Db(err.to_string()))?;
    conn.batch_execute("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;")
        .map_err(|err| Error::Db(err.to_string()))?;
    conn.run_pending_migrations(MIGRATIONS)
        .map_err(|err| Error::Db(err.to_string()))?;
    Ok(())
}

fn normalized_home(home: &str) -> String {
    crate::paths::normalize_home(home)
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn as_u64(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn as_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PROTOCOL_SFTP;

    fn new_task(parent: Option<&str>) -> NewTask {
        NewTask {
            parent_id: parent.map(str::to_string), op: "copy".into(),
            source_session_id: LOCAL_SESSION_ID.into(), source_name: "local".into(), source_path: "/source".into(),
            dest_session_id: LOCAL_SESSION_ID.into(), dest_name: "local".into(), dest_path: "/target".into(),
            is_dir: false, total_bytes: None, cache_path: None, payload: None,
        }
    }

    #[tokio::test]
    async fn simultaneous_clears_keep_unfinished_trees_and_count_each_removed_task_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("app.db")).await.unwrap();
        for (id, parent, status) in [
            ("root", None, "completed"),
            ("nested", Some("root"), "completed"),
            ("pending", Some("nested"), "paused"),
            ("skipped", Some("root"), "skipped"),
            ("failed", None, "failed"),
            ("done", None, "completed"),
            ("queued", None, "queued"),
            ("running", None, "running"),
            ("awaiting", None, "awaiting"),
        ] {
            db.insert_task_with_id(id, &new_task(parent)).await.unwrap();
            db.set_task_status(id, status, None).await.unwrap();
        }
        let (first, second) = tokio::join!(db.take_finished_tasks(), db.take_finished_tasks());
        let mut removed: Vec<_> = first.unwrap().into_iter().chain(second.unwrap()).map(|task| task.id).collect();
        removed.sort();
        assert_eq!(removed, ["done", "failed"]);
        assert_eq!(db.list_tasks().await.unwrap().len(), 7);
        db.set_task_status("pending", "completed", None).await.unwrap();
        let mut removed: Vec<_> = db.take_finished_tasks().await.unwrap().into_iter().map(|task| task.id).collect();
        removed.sort();
        assert_eq!(removed, ["nested", "pending", "root", "skipped"]);
        let mut remaining: Vec<_> = db.list_tasks().await.unwrap().into_iter().map(|task| task.id).collect();
        remaining.sort();
        assert_eq!(remaining, ["awaiting", "queued", "running"]);
    }

    #[tokio::test]
    async fn clearing_rolls_back_every_batch_if_a_later_delete_fails() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("app.db")).await.unwrap();
        for number in 0..501 {
            let id = format!("done-{number:04}");
            db.insert_task_with_id(&id, &new_task(None)).await.unwrap();
            db.set_task_status(&id, "completed", None).await.unwrap();
        }
        let mut conn = db.conn().await.unwrap();
        diesel::sql_query("UPDATE transfer_tasks SET created_at = id").execute(&mut conn).await.unwrap();
        diesel::sql_query("CREATE TRIGGER block_last_task_delete BEFORE DELETE ON transfer_tasks WHEN OLD.id = 'done-0500' BEGIN SELECT RAISE(ABORT, 'injected delete failure'); END")
            .execute(&mut conn).await.unwrap();
        assert!(db.take_finished_tasks().await.is_err());
        assert_eq!(db.list_tasks().await.unwrap().len(), 501, "the first batch must not disappear on failure");
        diesel::sql_query("DROP TRIGGER block_last_task_delete").execute(&mut conn).await.unwrap();
        assert_eq!(db.take_finished_tasks().await.unwrap().len(), 501);
        assert!(db.list_tasks().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn removes_retired_theme_and_migrates_only_its_selection() {
        for selected in ["liquid-glass", "light", "dark", "personal"] {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("app.db");
            let db = Db::open(&path).await.expect("open");
            let custom = Theme {
                id: "personal".into(),
                name: "Personal".into(),
                builtin: false,
                tokens: ThemeTokens { accent: "#123456".into(), ..ThemeTokens::dark() },
            };
            db.insert_theme(&custom).await.expect("custom theme");
            db.insert_theme(&Theme {
                id: "liquid-glass".into(), name: "液态玻璃".into(), builtin: true, tokens: ThemeTokens::dark(),
            }).await.expect("retired built-in");
            db.set_setting("theme_id", selected).await.expect("selected theme");
            db.set_setting("liquid_glass_rev", "3").await.expect("old revision");
            db.set_setting("default_theme_liquid_glass", "1").await.expect("old default");
            db.set_setting("concurrent_transfers", "9").await.expect("unrelated setting");
            // Simulate the database just before this upgrade, so reopening runs
            // the real migration against an existing selection and saved themes.
            diesel::sql_query("DELETE FROM __diesel_schema_migrations WHERE version = '20261027000006'")
                .execute(&mut db.conn().await.expect("connection"))
                .await.expect("pending upgrade");
            drop(db);

            for _ in 0..2 {
                let db = Db::open(&path).await.expect("reopen");
                let themes = db.list_themes().await.expect("themes");
                assert_eq!(themes.len(), 3);
                assert!(themes.iter().all(|theme| theme.id != "liquid-glass"));
                assert_eq!(db.theme(&custom.id).await.expect("custom").tokens, custom.tokens);
                let expected = if selected == "liquid-glass" { DEFAULT_THEME_ID } else { selected };
                let settings = db.load_settings().await.expect("settings");
                assert_eq!(settings.theme_id, expected);
                assert_eq!(settings.concurrent_transfers, 9);
                for key in ["liquid_glass_rev", "default_theme_liquid_glass"] {
                    assert!(db.get_setting(key).await.expect("retired setting").is_none());
                }
            }
        }
    }

    #[tokio::test]
    async fn seeds_local_session_and_roundtrips_remote() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Db::open(&dir.path().join("app.db")).await.expect("open");
        let sessions = db.list_sessions().await.expect("list");
        assert!(sessions.iter().any(|session| session.id == LOCAL_SESSION_ID));
        let id = uuid::Uuid::new_v4().to_string();
        db.insert_session(
            &id,
            &NewSession {
                name: "lab".into(),
                protocol: PROTOCOL_SFTP.into(),
                host: Some("127.0.0.1".into()),
                port: Some(22),
                username: Some("me".into()),
                auth_kind: "password".into(),
                key_path: None,
                secret: None,
                ftp_passive: true,
                ftp_explicit_tls: false,
                home_dir: "~".into(),
            },
            Some((Some("file:lab".into()), Some("blob".into()))),
        )
        .await
        .expect("insert");
        let loaded = db.session(&id).await.expect("session");
        assert_eq!(loaded.host.as_deref(), Some("127.0.0.1"));
        assert_eq!(loaded.home_dir, "~");
        assert_eq!(loaded.secret_blob.as_deref(), Some("blob"));
        let settings = db.load_settings().await.expect("settings");
        assert_eq!(settings.theme_id, DEFAULT_THEME_ID);
        let themes = db.list_themes().await.expect("themes");
        assert_eq!(themes.len(), 2);
        assert!(themes.iter().all(|theme| theme.builtin && matches!(theme.id.as_str(), "light" | "dark")));
        assert!(settings.auto_resume);
    }
}
