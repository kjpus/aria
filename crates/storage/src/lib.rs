//! SQLite persistence (`AppDatabase`), schema migrations, and settings storage
//! (`SettingsStore`). All connections enable `PRAGMA foreign_keys = ON` and a
//! 5-second `busy_timeout`.

mod database;
mod secret_box;
mod settings_store;

pub use database::{AppDatabase, PersistedState, StorageError};
pub use secret_box::register_platform_secret_cipher;
pub use settings_store::SettingsStore;
