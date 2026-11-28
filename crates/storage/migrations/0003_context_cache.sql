create table if not exists context_notes_cache (
  cache_key text primary key,
  payload_json text not null,
  updated_at text not null
);
