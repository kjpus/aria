use std::collections::BTreeMap;

use aria_domain::{AudioPropertiesSnapshot, ScannedTrack};
use aria_library::manifest::{
    build_album_manifest, build_master_album_summary, build_master_library_index,
    deserialize_manifest, deserialize_master_index, derive_systematic_folder_name,
    serialize_manifest, serialize_master_index,
};
use aria_remote_storage::{ensure_within_quota, evaluate_quota, FilesystemBackend, RemoteStorageBackend};

#[tokio::test]
async fn test_full_remote_album_upload_and_master_index_lifecycle() {
    let temp_root = std::env::temp_dir().join(format!("aria_int_test_{}", std::process::id()));
    let backend = FilesystemBackend::new(&temp_root);

    // 1. Prepare sample tracks
    let mut mapped1 = BTreeMap::new();
    mapped1.insert("composer".to_string(), vec!["Johannes Brahms".to_string()]);
    mapped1.insert("album".to_string(), vec!["Symphony No. 1 in C minor, Op. 68".to_string()]);
    mapped1.insert("title".to_string(), vec!["I. Un poco sostenuto - Allegro".to_string()]);
    mapped1.insert("track_number".to_string(), vec!["1".to_string()]);
    mapped1.insert("catalog".to_string(), vec!["Op. 68".to_string()]);

    let track1 = ScannedTrack {
        id: "local_t1".to_string(),
        path: "dummy_brahms_1.flac".to_string(),
        file_name: "brahms_1.flac".to_string(),
        album_art_path: None,
        file_size_bytes: None,
        modified_unix_secs: None,
        audio: AudioPropertiesSnapshot {
            format: "FLAC".to_string(),
            duration_ms: 840_000,
            sample_rate: Some(96000),
            bit_depth: Some(24),
            channels: Some(2),
        },
        raw_tags: BTreeMap::new(),
        mapped_fields: mapped1,
    };

    // 2. Build Album Manifest
    let manifest = build_album_manifest(
        "Symphony No. 1 in C minor, Op. 68",
        &[track1],
        Some("cover.jpg".to_string()),
        false,
    )
    .expect("build manifest");

    let relative_folder = derive_systematic_folder_name(&manifest);
    assert_eq!(relative_folder, "Johannes Brahms/Symphony No. 1 in C minor, Op. 68");

    // 3. Quota pre-flight check
    let estimated_bytes = manifest.tracks.iter().map(|t| t.file_size_bytes).sum::<u64>() + 50_000;
    let quota_limit = Some(500_000_000); // 500 MB
    let quota_check = evaluate_quota(0, estimated_bytes, quota_limit);
    assert!(quota_check.fits);
    assert!(ensure_within_quota(0, estimated_bytes, quota_limit).is_ok());

    // 4. Ensure album directory exists on remote target
    backend
        .ensure_directory(&relative_folder)
        .await
        .expect("ensure album folder");

    // 5. Upload simulated audio file
    let dummy_audio_file = temp_root.join("local_source_brahms.flac");
    tokio::fs::write(&dummy_audio_file, b"MOCK_FLAC_AUDIO_PAYLOAD")
        .await
        .expect("write dummy audio");

    let remote_audio_path = format!("{}/{}", relative_folder, manifest.tracks[0].relative_file_name);
    let uploaded_ref = backend
        .upload_file(&dummy_audio_file, &remote_audio_path, None)
        .await
        .expect("upload track audio");
    assert_eq!(uploaded_ref.size_bytes, 23);

    // 6. Write aria-manifest.json into the album directory
    let manifest_json = serialize_manifest(&manifest).expect("serialize manifest");
    let remote_manifest_path = format!("{}/aria-manifest.json", relative_folder);
    backend
        .write_bytes(&remote_manifest_path, manifest_json.as_bytes())
        .await
        .expect("write manifest to remote");

    // 7. Write cover.jpg
    let remote_cover_path = format!("{}/cover.jpg", relative_folder);
    backend
        .write_bytes(&remote_cover_path, b"MOCK_JPEG_DATA")
        .await
        .expect("write cover to remote");

    // 8. Create and write root master index (aria-library-index.json)
    let album_summary = build_master_album_summary(&manifest, &relative_folder);
    let master_index = build_master_library_index(vec![album_summary]);
    let master_json = serialize_master_index(&master_index).expect("serialize master index");
    backend
        .write_bytes("aria-library-index.json", master_json.as_bytes())
        .await
        .expect("write master index");

    // 9. Verify client can read and deserialize both
    let read_index_bytes = backend
        .read_bytes("aria-library-index.json")
        .await
        .expect("read master index");
    let read_index = deserialize_master_index(std::str::from_utf8(&read_index_bytes).unwrap())
        .expect("deserialize master index");
    assert_eq!(read_index.albums.len(), 1);
    assert_eq!(read_index.albums[0].album_id, manifest.album_id);

    let read_manifest_bytes = backend
        .read_bytes(&remote_manifest_path)
        .await
        .expect("read album manifest");
    let read_manifest = deserialize_manifest(std::str::from_utf8(&read_manifest_bytes).unwrap())
        .expect("deserialize album manifest");
    assert_eq!(read_manifest.album_id, manifest.album_id);
    assert_eq!(read_manifest.tracks[0].track_id, manifest.tracks[0].track_id);

    // 10. Check storage usage
    let usage = backend.get_storage_usage().await.expect("storage usage");
    assert!(usage.used_bytes > 0);

    // 11. Cleanup test files
    let _ = tokio::fs::remove_dir_all(&temp_root).await;
}

#[tokio::test]
async fn test_sync_remote_library_full_pipeline() {
    use std::collections::HashSet;
    use std::sync::Arc;
    use aria_domain::{RemoteBackendType, RemoteTarget};
    use aria_remote_storage::{sync_remote_library, upload_album, UploadOptions};

    let temp_root = std::env::temp_dir().join(format!("aria_sync_test_{}", std::process::id()));
    let artwork_cache_dir = temp_root.join("local_artwork");
    let dummy_audio_dir = temp_root.join("source_music");
    tokio::fs::create_dir_all(&dummy_audio_dir).await.expect("create audio dir");

    let backend = Arc::new(FilesystemBackend::new(temp_root.join("remote_store")));

    let target = RemoteTarget {
        id: "target_test_1".to_string(),
        name: "Test Remote Store".to_string(),
        backend_type: RemoteBackendType::Filesystem,
        storage_limit_bytes: None,
        is_enabled: true,
        config_json: String::new(),
    };

    // 1. Prepare dummy audio and cover files
    let dummy_audio_file = dummy_audio_dir.join("track1.flac");
    tokio::fs::write(&dummy_audio_file, b"MOCK_FLAC_STREAM_DATA").await.expect("write audio");
    let dummy_cover_file = dummy_audio_dir.join("cover.jpg");
    tokio::fs::write(&dummy_cover_file, b"MOCK_COVER_JPEG").await.expect("write cover");

    let mut mapped = BTreeMap::new();
    mapped.insert("composer".to_string(), vec!["Ludwig van Beethoven".to_string()]);
    mapped.insert("album".to_string(), vec!["Symphony No. 5 in C minor, Op. 67".to_string()]);
    mapped.insert("title".to_string(), vec!["I. Allegro con brio".to_string()]);
    mapped.insert("track_number".to_string(), vec!["1".to_string()]);

    let track = ScannedTrack {
        id: "track_lvb_5_1".to_string(),
        path: dummy_audio_file.to_string_lossy().to_string(),
        file_name: "track1.flac".to_string(),
        album_art_path: Some(dummy_cover_file.to_string_lossy().to_string()),
        file_size_bytes: None,
        modified_unix_secs: None,
        audio: AudioPropertiesSnapshot {
            format: "FLAC".to_string(),
            duration_ms: 450_000,
            sample_rate: Some(44100),
            bit_depth: Some(16),
            channels: Some(2),
        },
        raw_tags: BTreeMap::new(),
        mapped_fields: mapped,
    };

    // 2. Upload album from computer 1
    let upload_options = UploadOptions {
        compute_checksums: false,
        current_target_usage_bytes: 0,
        ..Default::default()
    };
    let upload_res = upload_album(
        backend.clone(),
        &target,
        "Symphony No. 5 in C minor, Op. 67",
        &[track],
        upload_options,
        None,
    )
    .await
    .expect("upload album");
    assert!(!upload_res.synced_items.is_empty());

    // 3. Now simulate computer 2 syncing the remote library
    let mut known_tracks = HashSet::new();
    let mut known_folders = HashSet::new();
    let empty_album_times = std::collections::HashMap::new();
    let sync_res = sync_remote_library(
        backend.clone(),
        &target,
        &artwork_cache_dir,
        &known_tracks,
        &known_folders,
        None,
        &empty_album_times,
        None,
    )
    .await
    .expect("sync remote library");

    assert_eq!(sync_res.new_albums_count, 1);
    assert_eq!(sync_res.new_tracks_count, 1);
    assert_eq!(sync_res.synced_tracks.len(), 1);
    assert!(sync_res.master_index_updated_at.is_some());
    assert!(sync_res.synced_tracks[0].path.starts_with("remote://target_test_1/"));
    assert_eq!(sync_res.synced_tracks[0].mapped_fields["composer"][0], "Ludwig van Beethoven");

    // Verify cover art was cached locally
    assert!(sync_res.synced_tracks[0].album_art_path.is_some());
    let cached_art = std::path::Path::new(sync_res.synced_tracks[0].album_art_path.as_ref().unwrap());
    assert!(cached_art.exists(), "cached artwork should exist on disk");

    // 4. Test syncing again when tracks are already known: should return 0 new
    for t in &sync_res.synced_tracks {
        known_tracks.insert(t.id.clone());
    }
    for f in &sync_res.valid_remote_folders {
        known_folders.insert(f.clone());
    }
    let mut album_times = std::collections::HashMap::new();
    if let Some(album_item) = sync_res.synced_items.iter().find(|i| i.item_type == "album") {
        album_times.insert(album_item.item_id.clone(), album_item.last_synced_at.clone());
    }
    let sync_res_again = sync_remote_library(
        backend.clone(),
        &target,
        &artwork_cache_dir,
        &known_tracks,
        &known_folders,
        None,
        &album_times,
        None,
    )
    .await
    .expect("sync again");
    assert_eq!(sync_res_again.new_albums_count, 0);
    assert_eq!(sync_res_again.new_tracks_count, 0);

    // 5. Test master index early-exit when target_last_synced_at matches
    let sync_res_early_exit = sync_remote_library(
        backend.clone(),
        &target,
        &artwork_cache_dir,
        &known_tracks,
        &known_folders,
        sync_res.master_index_updated_at.as_deref(),
        &album_times,
        None,
    )
    .await
    .expect("sync early exit");
    assert_eq!(sync_res_early_exit.new_albums_count, 0);
    assert_eq!(sync_res_early_exit.new_tracks_count, 0);
    assert!(sync_res_early_exit.synced_tracks.is_empty());

    // 6. Test uploading a playlist to the remote target
    use aria_domain::{Playlist, RemotePlaylistTrack};
    use aria_remote_storage::{sync_remote_playlists, upload_playlist};

    let playlist = Playlist {
        id: "playlist_fav_beethoven".to_string(),
        name: "Beethoven Masterpieces".to_string(),
        collage_seed: 7,
        track_ids: vec![sync_res.synced_tracks[0].id.clone()],
        created_at: Some("2026-10-22T10:00:00Z".to_string()),
    };

    let playlist_tracks = vec![RemotePlaylistTrack {
        track_id: sync_res.synced_tracks[0].id.clone(),
        relative_path: "Ludwig van Beethoven/Symphony No. 5 in C minor, Op. 67/01 - I. Allegro con brio.flac".to_string(),
        title: "I. Allegro con brio".to_string(),
        composer: Some("Ludwig van Beethoven".to_string()),
        album: Some("Symphony No. 5 in C minor, Op. 67".to_string()),
        duration_ms: 450_000,
    }];

    let playlist_item = upload_playlist(
        backend.clone(),
        &target,
        &playlist,
        &playlist_tracks,
        None,
    )
    .await
    .expect("upload playlist");

    assert_eq!(playlist_item.item_id, "playlist_fav_beethoven");
    assert_eq!(playlist_item.item_type, "playlist");
    assert_eq!(playlist_item.remote_path, "playlists/playlist_fav_beethoven.json");

    // Verify playlist files on remote storage
    let playlist_json_bytes = backend
        .read_bytes("playlists/playlist_fav_beethoven.json")
        .await
        .expect("read remote playlist json");
    assert!(!playlist_json_bytes.is_empty());

    let m3u8_bytes = backend
        .read_bytes("playlists/Beethoven Masterpieces.m3u8")
        .await
        .expect("read remote playlist m3u8");
    let m3u8_str = String::from_utf8_lossy(&m3u8_bytes);
    assert!(m3u8_str.starts_with("#EXTM3U"));
    assert!(m3u8_str.contains("../Ludwig van Beethoven/Symphony No. 5 in C minor, Op. 67/01 - I. Allegro con brio.flac"));

    let playlists_index_bytes = backend
        .read_bytes("aria-playlists-index.json")
        .await
        .expect("read remote playlists index");
    assert!(!playlists_index_bytes.is_empty());

    // 7. Test sync_remote_playlists discovers and deserializes the remote playlist
    let remote_playlists = sync_remote_playlists(backend.clone(), &target)
        .await
        .expect("sync remote playlists");
    assert_eq!(remote_playlists.len(), 1);
    assert_eq!(remote_playlists[0].playlist_id, "playlist_fav_beethoven");
    assert_eq!(remote_playlists[0].name, "Beethoven Masterpieces");
    assert_eq!(remote_playlists[0].tracks.len(), 1);
    assert_eq!(remote_playlists[0].tracks[0].track_id, sync_res.synced_tracks[0].id);

    // 8. Cleanup
    let _ = tokio::fs::remove_dir_all(&temp_root).await;
}

#[tokio::test]
async fn test_deduplication_and_skip_unchanged_tracks_and_playlists() {
    use std::sync::Arc;
    use aria_domain::{Playlist, RemoteBackendType, RemotePlaylistTrack, RemoteTarget};
    use aria_library::manifest::deserialize_manifest;
    use aria_remote_storage::{upload_album, upload_playlist, UploadOptions};

    let temp_root = std::env::temp_dir().join(format!("aria_dedup_test_{}", std::process::id()));
    let dummy_audio_dir = temp_root.join("source_music");
    tokio::fs::create_dir_all(&dummy_audio_dir).await.expect("create audio dir");

    let backend = Arc::new(FilesystemBackend::new(temp_root.join("remote_store")));

    let target = RemoteTarget {
        id: "target_dedup_1".to_string(),
        name: "Dedup Remote Store".to_string(),
        backend_type: RemoteBackendType::Filesystem,
        storage_limit_bytes: Some(1_000_000),
        is_enabled: true,
        config_json: String::new(),
    };

    // 1. Prepare dummy audio tracks and cover
    let dummy_audio_file1 = dummy_audio_dir.join("track1.flac");
    tokio::fs::write(&dummy_audio_file1, b"AUDIO_DATA_FOR_TRACK_1").await.expect("write track 1");
    let dummy_audio_file2 = dummy_audio_dir.join("track2.flac");
    tokio::fs::write(&dummy_audio_file2, b"AUDIO_DATA_FOR_TRACK_2").await.expect("write track 2");
    let dummy_cover_file = dummy_audio_dir.join("cover.jpg");
    tokio::fs::write(&dummy_cover_file, b"COVER_ART_JPEG").await.expect("write cover");

    let mut mapped1 = BTreeMap::new();
    mapped1.insert("composer".to_string(), vec!["Johannes Brahms".to_string()]);
    mapped1.insert("album".to_string(), vec!["Piano Concerto No. 1 in D minor, Op. 15".to_string()]);
    mapped1.insert("title".to_string(), vec!["I. Maestoso".to_string()]);
    mapped1.insert("track_number".to_string(), vec!["1".to_string()]);

    let track1 = ScannedTrack {
        id: "track_brahms_1_1".to_string(),
        path: dummy_audio_file1.to_string_lossy().to_string(),
        file_name: "track1.flac".to_string(),
        album_art_path: Some(dummy_cover_file.to_string_lossy().to_string()),
        file_size_bytes: None,
        modified_unix_secs: None,
        audio: AudioPropertiesSnapshot {
            format: "FLAC".to_string(),
            duration_ms: 600_000,
            sample_rate: Some(44100),
            bit_depth: Some(16),
            channels: Some(2),
        },
        raw_tags: BTreeMap::new(),
        mapped_fields: mapped1,
    };

    let mut mapped2 = BTreeMap::new();
    mapped2.insert("composer".to_string(), vec!["Johannes Brahms".to_string()]);
    mapped2.insert("album".to_string(), vec!["Piano Concerto No. 1 in D minor, Op. 15".to_string()]);
    mapped2.insert("title".to_string(), vec!["II. Adagio".to_string()]);
    mapped2.insert("track_number".to_string(), vec!["2".to_string()]);

    let track2 = ScannedTrack {
        id: "track_brahms_1_2".to_string(),
        path: dummy_audio_file2.to_string_lossy().to_string(),
        file_name: "track2.flac".to_string(),
        album_art_path: Some(dummy_cover_file.to_string_lossy().to_string()),
        file_size_bytes: None,
        modified_unix_secs: None,
        audio: AudioPropertiesSnapshot {
            format: "FLAC".to_string(),
            duration_ms: 700_000,
            sample_rate: Some(44100),
            bit_depth: Some(16),
            channels: Some(2),
        },
        raw_tags: BTreeMap::new(),
        mapped_fields: mapped2,
    };

    // 2. Upload only Track 1 first (simulating a playlist upload containing only 1 track of an album)
    let upload_options = UploadOptions {
        compute_checksums: false,
        current_target_usage_bytes: 0,
        ..Default::default()
    };
    let upload_res_1 = upload_album(
        backend.clone(),
        &target,
        "Piano Concerto No. 1 in D minor, Op. 15",
        std::slice::from_ref(&track1),
        upload_options,
        None,
    )
    .await
    .expect("upload track 1");
    assert_eq!(upload_res_1.synced_items.len(), 2); // 1 track + 1 album item

    // Verify remote manifest has 1 track
    let manifest_bytes = backend
        .read_bytes("Johannes Brahms/Piano Concerto No. 1 in D minor, Op. 15/aria-manifest.json")
        .await
        .expect("read manifest");
    let manifest: aria_domain::AlbumManifest =
        deserialize_manifest(&String::from_utf8_lossy(&manifest_bytes)).expect("deserialize manifest");
    assert_eq!(manifest.tracks.len(), 1);
    assert_eq!(manifest.tracks[0].relative_file_name, "01 - I. Maestoso.flac");

    // 3. Now upload Track 1 and Track 2 together
    // Track 1 should be recognized as already uploaded with identical content and skipped.
    // Track 2 should be uploaded.
    // The remote manifest should now contain BOTH tracks (merged).
    let upload_options_2 = UploadOptions {
        compute_checksums: false,
        current_target_usage_bytes: 50_000,
        ..Default::default()
    };
    let upload_res_2 = upload_album(
        backend.clone(),
        &target,
        "Piano Concerto No. 1 in D minor, Op. 15",
        &[track1.clone(), track2.clone()],
        upload_options_2,
        None,
    )
    .await
    .expect("upload track 1 and 2");
    assert_eq!(upload_res_2.synced_items.len(), 3); // 2 tracks + 1 album item

    let manifest_bytes_2 = backend
        .read_bytes("Johannes Brahms/Piano Concerto No. 1 in D minor, Op. 15/aria-manifest.json")
        .await
        .expect("read manifest 2");
    let manifest_2: aria_domain::AlbumManifest =
        deserialize_manifest(&String::from_utf8_lossy(&manifest_bytes_2)).expect("deserialize manifest 2");
    assert_eq!(manifest_2.tracks.len(), 2);
    assert_eq!(manifest_2.tracks[0].relative_file_name, "01 - I. Maestoso.flac");
    assert_eq!(manifest_2.tracks[1].relative_file_name, "02 - II. Adagio.flac");

    // 4. Test uploading again when ALL tracks are already uploaded and unchanged
    // Even if storage usage is near quota limit, pre-flight check should pass because 0 new bytes are uploaded
    let near_limit_options = UploadOptions {
        compute_checksums: false,
        current_target_usage_bytes: 999_900, // Near 1MB limit; new bytes would exceed it
        ..Default::default()
    };
    let upload_res_3 = upload_album(
        backend.clone(),
        &target,
        "Piano Concerto No. 1 in D minor, Op. 15",
        &[track1.clone(), track2.clone()],
        near_limit_options,
        None,
    )
    .await
    .expect("upload unchanged album near quota limit should succeed");
    assert_eq!(upload_res_3.synced_items.len(), 3);

    // 5. Test playlist upload deduplication
    let playlist = Playlist {
        id: "playlist_brahms".to_string(),
        name: "Brahms Favorites".to_string(),
        collage_seed: 42,
        track_ids: vec![track1.id.clone(), track2.id.clone()],
        created_at: Some("2026-10-22T10:00:00Z".to_string()),
    };

    let playlist_tracks = vec![
        RemotePlaylistTrack {
            track_id: track1.id.clone(),
            relative_path: "Johannes Brahms/Piano Concerto No. 1 in D minor, Op. 15/01 - I. Maestoso.flac".to_string(),
            title: "I. Maestoso".to_string(),
            composer: Some("Johannes Brahms".to_string()),
            album: Some("Piano Concerto No. 1 in D minor, Op. 15".to_string()),
            duration_ms: 600_000,
        },
        RemotePlaylistTrack {
            track_id: track2.id.clone(),
            relative_path: "Johannes Brahms/Piano Concerto No. 1 in D minor, Op. 15/02 - II. Adagio.flac".to_string(),
            title: "II. Adagio".to_string(),
            composer: Some("Johannes Brahms".to_string()),
            album: Some("Piano Concerto No. 1 in D minor, Op. 15".to_string()),
            duration_ms: 700_000,
        },
    ];

    let p_item_1 = upload_playlist(
        backend.clone(),
        &target,
        &playlist,
        &playlist_tracks,
        None,
    )
    .await
    .expect("upload playlist 1st time");
    assert_eq!(p_item_1.item_id, "playlist_brahms");

    // Upload identical playlist second time: succeeds and skips rewriting
    let p_item_2 = upload_playlist(
        backend.clone(),
        &target,
        &playlist,
        &playlist_tracks,
        None,
    )
    .await
    .expect("upload playlist 2nd time");
    assert_eq!(p_item_2.item_id, "playlist_brahms");

    // Cleanup
    let _ = tokio::fs::remove_dir_all(&temp_root).await;
}

#[tokio::test]
async fn test_upload_album_continues_on_track_failure() {
    use std::sync::Arc;
    use chrono::Utc;
    use aria_domain::{RemoteBackendType, RemoteTarget};
    use aria_remote_storage::{upload_album, UploadOptions};

    let temp_root = std::env::temp_dir().join(format!("aria_test_failure_{}", Utc::now().timestamp_nanos_opt().unwrap_or(0)));
    let local_dir = temp_root.join("local");
    let remote_dir = temp_root.join("remote");
    tokio::fs::create_dir_all(&local_dir).await.unwrap();
    tokio::fs::create_dir_all(&remote_dir).await.unwrap();

    let backend: Arc<dyn RemoteStorageBackend> = Arc::new(FilesystemBackend::new(&remote_dir));
    let target = RemoteTarget {
        id: "target_fail_test".to_string(),
        name: "Test Target".to_string(),
        backend_type: RemoteBackendType::Filesystem,
        storage_limit_bytes: Some(10_000_000),
        is_enabled: true,
        config_json: String::new(),
    };

    // Track 1 exists on disk
    let valid_track_path = local_dir.join("01 - Valid.flac");
    tokio::fs::write(&valid_track_path, b"valid flac audio bytes").await.unwrap();

    // Track 2 does NOT exist on disk
    let missing_track_path = local_dir.join("02 - Missing.flac");

    let mut mapped1 = BTreeMap::new();
    mapped1.insert("title".to_string(), vec!["Valid Movement".to_string()]);
    mapped1.insert("composer".to_string(), vec!["Franz Schubert".to_string()]);
    mapped1.insert("album".to_string(), vec!["Winterreise, D. 911".to_string()]);
    mapped1.insert("track_number".to_string(), vec!["1".to_string()]);

    let mut mapped2 = BTreeMap::new();
    mapped2.insert("title".to_string(), vec!["Missing Movement".to_string()]);
    mapped2.insert("composer".to_string(), vec!["Franz Schubert".to_string()]);
    mapped2.insert("album".to_string(), vec!["Winterreise, D. 911".to_string()]);
    mapped2.insert("track_number".to_string(), vec!["2".to_string()]);

    let track1 = ScannedTrack {
        id: "track_valid".to_string(),
        path: valid_track_path.to_string_lossy().to_string(),
        file_name: "01 - Valid.flac".to_string(),
        album_art_path: None,
        file_size_bytes: None,
        modified_unix_secs: None,
        audio: AudioPropertiesSnapshot {
            duration_ms: 180_000,
            sample_rate: Some(44100),
            bit_depth: Some(16),
            channels: Some(2),
            format: "FLAC".to_string(),
        },
        raw_tags: BTreeMap::new(),
        mapped_fields: mapped1,
    };

    let track2 = ScannedTrack {
        id: "track_missing".to_string(),
        path: missing_track_path.to_string_lossy().to_string(),
        file_name: "02 - Missing.flac".to_string(),
        album_art_path: None,
        file_size_bytes: None,
        modified_unix_secs: None,
        audio: AudioPropertiesSnapshot {
            duration_ms: 200_000,
            sample_rate: Some(44100),
            bit_depth: Some(16),
            channels: Some(2),
            format: "FLAC".to_string(),
        },
        raw_tags: BTreeMap::new(),
        mapped_fields: mapped2,
    };

    let upload_options = UploadOptions {
        compute_checksums: false,
        current_target_usage_bytes: 0,
        ..Default::default()
    };

    let result = upload_album(
        backend.clone(),
        &target,
        "Winterreise, D. 911",
        &[track1, track2],
        upload_options,
        None,
    )
    .await
    .expect("upload album should succeed even if individual tracks fail");

    // Track 2 should be in failed_items
    assert_eq!(result.failed_items.len(), 1);
    assert_eq!(result.failed_items[0].title, "Missing Movement");
    assert_eq!(result.failed_items[0].path, missing_track_path.to_string_lossy().to_string());
    assert!(!result.failed_items[0].error.is_empty());

    // Track 1 should be in synced_items
    assert!(result.synced_items.iter().any(|i| i.item_type == "track"));
    // Album synced item should be present
    assert!(result.synced_items.iter().any(|i| i.item_type == "album"));

    // Verify remote manifest only contains the valid track
    let manifest_bytes = backend
        .read_bytes("Franz Schubert/Winterreise, D. 911/aria-manifest.json")
        .await
        .expect("read manifest");
    let manifest: aria_domain::AlbumManifest =
        deserialize_manifest(&String::from_utf8_lossy(&manifest_bytes)).expect("deserialize manifest");
    assert_eq!(manifest.tracks.len(), 1);
    assert_eq!(manifest.tracks[0].relative_file_name, "01 - Valid Movement.flac");
    assert_eq!(result.synced_items[0].item_id, manifest.tracks[0].track_id);

    // Cleanup
    let _ = tokio::fs::remove_dir_all(&temp_root).await;
}

#[tokio::test]
async fn test_upload_album_with_library_roots_and_multi_disc() {
    use std::sync::Arc;
    use aria_domain::{RemoteBackendType, RemoteTarget};
    use aria_library::manifest::album_id_for_track;
    use aria_remote_storage::{sync_remote_library, upload_album, FilesystemBackend, UploadOptions};

    let temp_root = std::env::temp_dir().join(format!("aria_roots_test_{}", std::process::id()));
    let library_root = temp_root.join("Music");
    let disc1_dir = library_root.join("Classical").join("Vivaldi - Four Seasons (Carmignola)").join("Disc 1");
    let disc2_dir = library_root.join("Classical").join("Vivaldi - Four Seasons (Carmignola)").join("Disc 2");
    let remote_dir = temp_root.join("remote");

    tokio::fs::create_dir_all(&disc1_dir).await.expect("create disc 1");
    tokio::fs::create_dir_all(&disc2_dir).await.expect("create disc 2");
    tokio::fs::create_dir_all(&remote_dir).await.expect("create remote");

    let t1_path = disc1_dir.join("01.flac");
    let t2_path = disc2_dir.join("01.flac");
    tokio::fs::write(&t1_path, b"dummy audio disc 1").await.expect("write t1");
    tokio::fs::write(&t2_path, b"dummy audio disc 2").await.expect("write t2");

    let backend = Arc::new(FilesystemBackend::new(&remote_dir));
    let target = RemoteTarget {
        id: "target_roots".to_string(),
        name: "Test Target".to_string(),
        backend_type: RemoteBackendType::Filesystem,
        is_enabled: true,
        storage_limit_bytes: None,
        config_json: String::new(),
    };

    let mut mapped1 = BTreeMap::new();
    mapped1.insert("album".to_string(), vec!["Four Seasons".to_string()]);
    mapped1.insert("title".to_string(), vec!["Spring - I. Allegro".to_string()]);
    mapped1.insert("disk_number".to_string(), vec!["1".to_string()]);
    mapped1.insert("track_number".to_string(), vec!["1".to_string()]);
    mapped1.insert("soloist".to_string(), vec!["Carmignola".to_string()]);

    let track1 = ScannedTrack {
        id: "local_t1".to_string(),
        path: t1_path.to_string_lossy().to_string(),
        file_name: "01.flac".to_string(),
        album_art_path: None,
        file_size_bytes: None,
        modified_unix_secs: None,
        audio: AudioPropertiesSnapshot {
            duration_ms: 180_000,
            sample_rate: Some(44100),
            bit_depth: Some(16),
            channels: Some(2),
            format: "FLAC".to_string(),
        },
        raw_tags: BTreeMap::new(),
        mapped_fields: mapped1,
    };

    let mut mapped2 = BTreeMap::new();
    mapped2.insert("album".to_string(), vec!["Four Seasons".to_string()]);
    mapped2.insert("title".to_string(), vec!["Summer - I. Allegro".to_string()]);
    mapped2.insert("disk_number".to_string(), vec!["2".to_string()]);
    mapped2.insert("track_number".to_string(), vec!["1".to_string()]);
    mapped2.insert("soloist".to_string(), vec!["Brunello".to_string()]); // different soloist!

    let track2 = ScannedTrack {
        id: "local_t2".to_string(),
        path: t2_path.to_string_lossy().to_string(),
        file_name: "01.flac".to_string(),
        album_art_path: None,
        file_size_bytes: None,
        modified_unix_secs: None,
        audio: AudioPropertiesSnapshot {
            duration_ms: 200_000,
            sample_rate: Some(44100),
            bit_depth: Some(16),
            channels: Some(2),
            format: "FLAC".to_string(),
        },
        raw_tags: BTreeMap::new(),
        mapped_fields: mapped2,
    };

    let upload_options = UploadOptions {
        compute_checksums: false,
        current_target_usage_bytes: 0,
        library_roots: vec![library_root.to_string_lossy().to_string()],
        ..Default::default()
    };

    let res = upload_album(
        backend.clone(),
        &target,
        "Four Seasons",
        &[track1.clone(), track2.clone()],
        upload_options,
        None,
    )
    .await
    .expect("upload album");

    assert_eq!(res.new_tracks_uploaded, 2);

    // Verify remote manifest is located at the relative path from library root (ignoring Disc 1/Disc 2)
    let manifest_bytes = backend
        .read_bytes("Classical/Vivaldi - Four Seasons (Carmignola)/aria-manifest.json")
        .await
        .expect("read manifest");
    let manifest: aria_domain::AlbumManifest =
        deserialize_manifest(&String::from_utf8_lossy(&manifest_bytes)).expect("deserialize manifest");
    assert_eq!(manifest.album_path, Some("Classical/Vivaldi - Four Seasons (Carmignola)".to_string()));
    assert_eq!(manifest.tracks.len(), 2);

    // Verify sync_remote_library tags the remote tracks with album_path
    let art_cache_dir = temp_root.join("art_cache");
    let sync_res = sync_remote_library(
        backend.clone(),
        &target,
        &art_cache_dir,
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        None,
        &std::collections::HashMap::new(),
        None,
    )
    .await
    .expect("sync remote library");

    assert_eq!(sync_res.synced_tracks.len(), 2);
    let r1 = &sync_res.synced_tracks[0];
    let r2 = &sync_res.synced_tracks[1];
    assert_eq!(
        r1.mapped_fields.get("album_path").and_then(|v| v.first()).map(|s| s.as_str()),
        Some("Classical/Vivaldi - Four Seasons (Carmignola)")
    );
    assert_eq!(
        r2.mapped_fields.get("album_path").and_then(|v| v.first()).map(|s| s.as_str()),
        Some("Classical/Vivaldi - Four Seasons (Carmignola)")
    );

    // Verify album_id_for_track produces the SAME album ID for both tracks even though they have different soloists
    let id1 = album_id_for_track(r1);
    let id2 = album_id_for_track(r2);
    assert_eq!(id1, id2, "Remote tracks from the same album with different soloists must NOT split");

    // Cleanup
    let _ = tokio::fs::remove_dir_all(&temp_root).await;
}

#[tokio::test]
async fn test_upload_album_does_not_wipe_master_index_on_transient_read_error() {
    use aria_domain::{RemoteBackendType, RemoteTarget};
    use aria_remote_storage::{
        upload_album, RemoteFileRef, RemoteStorageBackend, RemoteStorageError, StorageStatus,
        StorageUsage, TransferProgress, UploadOptions,
    };
    use async_trait::async_trait;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use tokio::sync::mpsc;

    struct TransientIndexErrorBackend {
        inner: FilesystemBackend,
        fail_index_read: AtomicBool,
    }

    #[async_trait]
    impl RemoteStorageBackend for TransientIndexErrorBackend {
        fn provider_id(&self) -> &'static str {
            self.inner.provider_id()
        }
        async fn test_connection(&self) -> Result<StorageStatus, RemoteStorageError> {
            self.inner.test_connection().await
        }
        async fn get_storage_usage(&self) -> Result<StorageUsage, RemoteStorageError> {
            self.inner.get_storage_usage().await
        }
        async fn ensure_directory(&self, path: &str) -> Result<String, RemoteStorageError> {
            self.inner.ensure_directory(path).await
        }
        async fn upload_file(
            &self,
            local_path: &Path,
            remote_path: &str,
            progress: Option<mpsc::Sender<TransferProgress>>,
        ) -> Result<RemoteFileRef, RemoteStorageError> {
            self.inner.upload_file(local_path, remote_path, progress).await
        }
        async fn write_bytes(&self, remote_path: &str, data: &[u8]) -> Result<(), RemoteStorageError> {
            self.inner.write_bytes(remote_path, data).await
        }
        async fn read_bytes(&self, remote_path: &str) -> Result<Vec<u8>, RemoteStorageError> {
            if remote_path == "aria-library-index.json"
                && self.fail_index_read.load(Ordering::SeqCst)
            {
                return Err(RemoteStorageError::ConnectionFailed(
                    "simulated transient network timeout".into(),
                ));
            }
            self.inner.read_bytes(remote_path).await
        }
        async fn delete_file(&self, remote_path: &str) -> Result<(), RemoteStorageError> {
            self.inner.delete_file(remote_path).await
        }
        async fn delete_directory(&self, remote_path: &str) -> Result<(), RemoteStorageError> {
            self.inner.delete_directory(remote_path).await
        }
        async fn clear_all_data(&self) -> Result<(), RemoteStorageError> {
            self.inner.clear_all_data().await
        }
    }

    let temp_root = std::env::temp_dir().join(format!(
        "aria_transient_index_test_{}",
        std::process::id()
    ));
    let _ = tokio::fs::remove_dir_all(&temp_root).await;
    let source_dir = temp_root.join("source");
    let remote_dir = temp_root.join("remote");
    tokio::fs::create_dir_all(&source_dir).await.unwrap();
    tokio::fs::create_dir_all(&remote_dir).await.unwrap();

    let t1_path = source_dir.join("01.flac");
    tokio::fs::write(&t1_path, b"FLAC AUDIO BYTES").await.unwrap();

    let inner = FilesystemBackend::new(&remote_dir);
    let seeded_index = r#"{"manifestVersion":1,"updatedAt":"2026-01-01T00:00:00Z","albums":[{"albumId":"alb_existing","title":"Existing Album","relativeFolder":"Existing","artworkFileName":null,"trackCount":1,"totalDurationMs":1000,"totalSizeBytes":100}]}"#;
    inner
        .write_bytes("aria-library-index.json", seeded_index.as_bytes())
        .await
        .unwrap();

    let backend = Arc::new(TransientIndexErrorBackend {
        inner,
        fail_index_read: AtomicBool::new(true),
    });

    let target = RemoteTarget {
        id: "t_transient".into(),
        name: "Transient Test".into(),
        backend_type: RemoteBackendType::Filesystem,
        is_enabled: true,
        storage_limit_bytes: None,
        config_json: String::new(),
    };

    let mut mapped = BTreeMap::new();
    mapped.insert("album".into(), vec!["New Album".into()]);
    mapped.insert("title".into(), vec!["Track 1".into()]);
    let track = ScannedTrack {
        id: "local_transient_1".into(),
        path: t1_path.to_string_lossy().to_string(),
        file_name: "01.flac".into(),
        album_art_path: None,
        file_size_bytes: None,
        modified_unix_secs: None,
        audio: AudioPropertiesSnapshot {
            duration_ms: 1000,
            sample_rate: Some(44100),
            bit_depth: Some(16),
            channels: Some(2),
            format: "FLAC".into(),
        },
        raw_tags: BTreeMap::new(),
        mapped_fields: mapped,
    };

    let res = upload_album(
        backend.clone(),
        &target,
        "New Album",
        &[track],
        UploadOptions {
            compute_checksums: false,
            current_target_usage_bytes: 0,
            library_roots: vec![],
            ..Default::default()
        },
        None,
    )
    .await;

    assert!(
        res.is_err(),
        "Transient index read error must fail upload instead of wiping remote index"
    );

    backend.fail_index_read.store(false, Ordering::SeqCst);
    let intact = backend.read_bytes("aria-library-index.json").await.unwrap();
    let intact_str = String::from_utf8_lossy(&intact);
    assert!(
        intact_str.contains("alb_existing"),
        "Existing master index must remain intact after transient read failure"
    );

    let _ = tokio::fs::remove_dir_all(&temp_root).await;
}

#[tokio::test]
async fn test_metadata_only_tag_edit_updates_manifest_and_index_without_reuploading_audio() {
    use std::sync::Arc;
    use aria_domain::{RemoteBackendType, RemoteTarget};
    use aria_remote_storage::{upload_album, UploadOptions};

    let temp_root = std::env::temp_dir().join(format!(
        "aria_meta_update_test_{}",
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let library_root = temp_root.join("Music");
    let album_dir = library_root.join("Bach - Goldberg");
    let remote_dir = temp_root.join("remote");
    tokio::fs::create_dir_all(&album_dir).await.unwrap();
    tokio::fs::create_dir_all(&remote_dir).await.unwrap();

    let t1_path = album_dir.join("01.flac");
    let t2_path = album_dir.join("02.flac");
    tokio::fs::write(&t1_path, b"SAME_SIZE_AUDIO_PAYLOAD_1").await.unwrap();
    tokio::fs::write(&t2_path, b"SAME_SIZE_AUDIO_PAYLOAD_2").await.unwrap();

    let backend = Arc::new(FilesystemBackend::new(&remote_dir));
    let target = RemoteTarget {
        id: "target_meta".into(),
        name: "Metadata Test".into(),
        backend_type: RemoteBackendType::Filesystem,
        is_enabled: true,
        storage_limit_bytes: None,
        config_json: String::new(),
    };

    let make_track = |id: &str, path: &std::path::Path, file_name: &str, title: &str, num: &str, album: &str, composer: &str, conductor: &str| {
        let mut mapped = BTreeMap::new();
        mapped.insert("album".into(), vec![album.into()]);
        mapped.insert("title".into(), vec![title.into()]);
        mapped.insert("track_number".into(), vec![num.into()]);
        mapped.insert("composer".into(), vec![composer.into()]);
        mapped.insert("conductor".into(), vec![conductor.into()]);
        ScannedTrack {
            id: id.into(),
            path: path.to_string_lossy().into_owned(),
            file_name: file_name.into(),
            album_art_path: None,
            file_size_bytes: None,
            modified_unix_secs: None,
            audio: AudioPropertiesSnapshot {
                duration_ms: 120_000,
                sample_rate: Some(44100),
                bit_depth: Some(16),
                channels: Some(2),
                format: "FLAC".into(),
            },
            raw_tags: BTreeMap::from([
                ("ALBUM".into(), vec![album.into()]),
                ("COMPOSER".into(), vec![composer.into()]),
                ("CONDUCTOR".into(), vec![conductor.into()]),
            ]),
            mapped_fields: mapped,
        }
    };

    let initial_tracks = vec![
        make_track("t1", &t1_path, "01.flac", "Aria", "1", "Goldberg", "Bach", "Old Conductor"),
        make_track("t2", &t2_path, "02.flac", "Variation 1", "2", "Goldberg", "Bach", "Old Conductor"),
    ];

    let options = UploadOptions {
        compute_checksums: false,
        current_target_usage_bytes: 0,
        library_roots: vec![library_root.to_string_lossy().into_owned()],
        ..Default::default()
    };

    let first = upload_album(backend.clone(), &target, "Goldberg", &initial_tracks, options.clone(), None)
        .await
        .expect("initial upload should succeed");
    assert_eq!(first.new_tracks_uploaded, 2);
    assert!(first.metadata_updated);

    // Re-uploading completely unchanged album hits fast-path with metadata_updated = false
    let noop = upload_album(backend.clone(), &target, "Goldberg", &initial_tracks, options.clone(), None)
        .await
        .expect("unchanged upload should succeed");
    assert_eq!(noop.new_tracks_uploaded, 0);
    assert_eq!(noop.already_synced_tracks, 2);
    assert!(!noop.metadata_updated);

    // Edit album/composer/conductor tags without changing file sizes or track titles
    let updated_tracks = vec![
        make_track(
            "t1",
            &t1_path,
            "01.flac",
            "Aria",
            "1",
            "Goldberg Variations, BWV 988",
            "Johann Sebastian Bach",
            "New Conductor",
        ),
        make_track(
            "t2",
            &t2_path,
            "02.flac",
            "Variation 1",
            "2",
            "Goldberg Variations, BWV 988",
            "Johann Sebastian Bach",
            "New Conductor",
        ),
    ];

    let second = upload_album(
        backend.clone(),
        &target,
        "Goldberg Variations, BWV 988",
        &updated_tracks,
        options,
        None,
    )
    .await
    .expect("metadata-only resync should succeed");

    assert_eq!(second.new_tracks_uploaded, 0, "audio files should not be re-uploaded");
    assert_eq!(second.already_synced_tracks, 2);
    assert!(second.metadata_updated, "manifest metadata should be refreshed");

    let manifest_bytes = backend
        .read_bytes("Bach - Goldberg/aria-manifest.json")
        .await
        .expect("read updated manifest");
    let manifest = deserialize_manifest(std::str::from_utf8(&manifest_bytes).unwrap()).unwrap();
    assert_eq!(manifest.title, "Goldberg Variations, BWV 988");
    assert_eq!(manifest.composers, vec!["Johann Sebastian Bach".to_string()]);
    assert_eq!(manifest.conductors, vec!["New Conductor".to_string()]);
    assert_eq!(manifest.tracks.len(), 2);
    assert_eq!(
        manifest.tracks[0].mapped_fields.get("conductor"),
        Some(&vec!["New Conductor".to_string()])
    );

    let index_bytes = backend
        .read_bytes("aria-library-index.json")
        .await
        .expect("read updated master index");
    let index = deserialize_master_index(std::str::from_utf8(&index_bytes).unwrap()).unwrap();
    assert_eq!(index.albums.len(), 1, "master index must not duplicate album for same folder");
    assert_eq!(index.albums[0].title, "Goldberg Variations, BWV 988");
    assert_eq!(index.albums[0].composers, vec!["Johann Sebastian Bach".to_string()]);
    assert_eq!(index.albums[0].conductors, vec!["New Conductor".to_string()]);

    let _ = tokio::fs::remove_dir_all(&temp_root).await;
}

#[tokio::test]
async fn test_renamed_track_replaces_manifest_entry_and_deletes_old_remote_file() {
    use std::sync::Arc;
    use aria_domain::{RemoteBackendType, RemoteTarget};
    use aria_remote_storage::{upload_album, UploadOptions};

    let temp_root = std::env::temp_dir().join(format!(
        "aria_rename_cleanup_test_{}",
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let library_root = temp_root.join("Music");
    let disc1_dir = library_root.join("Vivaldi - Four Seasons").join("Disc 1");
    let disc2_dir = library_root.join("Vivaldi - Four Seasons").join("Disc 2");
    let remote_dir = temp_root.join("remote");
    tokio::fs::create_dir_all(&disc1_dir).await.unwrap();
    tokio::fs::create_dir_all(&disc2_dir).await.unwrap();
    tokio::fs::create_dir_all(&remote_dir).await.unwrap();

    // Both discs use the same local filename "01.flac" to verify disambiguation
    let t1_path = disc1_dir.join("01.flac");
    let t2_path = disc2_dir.join("01.flac");
    tokio::fs::write(&t1_path, b"DISC_1_TRACK_1_AUDIO_DATA").await.unwrap();
    tokio::fs::write(&t2_path, b"DISC_2_TRACK_1_AUDIO_DATA").await.unwrap();

    let backend = Arc::new(FilesystemBackend::new(&remote_dir));
    let target = RemoteTarget {
        id: "target_rename".into(),
        name: "Rename Test".into(),
        backend_type: RemoteBackendType::Filesystem,
        is_enabled: true,
        storage_limit_bytes: None,
        config_json: String::new(),
    };

    let make_track = |id: &str, path: &std::path::Path, disc: &str, track_num: &str, title: &str, duration_ms: u64| {
        let mut mapped = BTreeMap::new();
        mapped.insert("album".into(), vec!["Four Seasons".into()]);
        mapped.insert("composer".into(), vec!["Antonio Vivaldi".into()]);
        mapped.insert("disk_number".into(), vec![disc.into()]);
        mapped.insert("track_number".into(), vec![track_num.into()]);
        mapped.insert("title".into(), vec![title.into()]);
        ScannedTrack {
            id: id.into(),
            path: path.to_string_lossy().into_owned(),
            file_name: "01.flac".into(),
            album_art_path: None,
            file_size_bytes: None,
            modified_unix_secs: None,
            audio: AudioPropertiesSnapshot {
                duration_ms,
                sample_rate: Some(44100),
                bit_depth: Some(16),
                channels: Some(2),
                format: "FLAC".into(),
            },
            raw_tags: BTreeMap::from([("TITLE".into(), vec![title.into()])]),
            mapped_fields: mapped,
        }
    };

    let options = UploadOptions {
        compute_checksums: false,
        current_target_usage_bytes: 0,
        library_roots: vec![library_root.to_string_lossy().into_owned()],
        ..Default::default()
    };

    let initial_tracks = vec![
        make_track("d1_t1", &t1_path, "1", "1", "Spring - I. Allegro", 180_000),
        make_track("d2_t1", &t2_path, "2", "1", "Summer - I. Allegro", 200_000),
    ];

    let first = upload_album(backend.clone(), &target, "Four Seasons", &initial_tracks, options.clone(), None)
        .await
        .expect("initial multi-disc upload should succeed");
    assert_eq!(first.new_tracks_uploaded, 2);

    let old_remote_file = remote_dir
        .join("Vivaldi - Four Seasons")
        .join("01 - Spring - I. Allegro.flac");
    let disc2_remote_file = remote_dir
        .join("Vivaldi - Four Seasons")
        .join("2-01 - Summer - I. Allegro.flac");
    assert!(old_remote_file.exists());
    assert!(disc2_remote_file.exists());

    // Rename Disc 1 Track 1 via tag edit (title changed)
    let updated_tracks = vec![
        make_track("d1_t1", &t1_path, "1", "1", "La Primavera - I. Allegro", 180_000),
        make_track("d2_t1", &t2_path, "2", "1", "Summer - I. Allegro", 200_000),
    ];

    let second = upload_album(backend.clone(), &target, "Four Seasons", &updated_tracks, options, None)
        .await
        .expect("resync after title rename should succeed");

    assert_eq!(second.new_tracks_uploaded, 1, "only the renamed track should be uploaded");
    assert_eq!(second.already_synced_tracks, 1, "unchanged disc 2 track should be skipped");
    assert!(second.metadata_updated);

    let new_remote_file = remote_dir
        .join("Vivaldi - Four Seasons")
        .join("01 - La Primavera - I. Allegro.flac");
    assert!(new_remote_file.exists(), "new remote filename should be uploaded");
    assert!(!old_remote_file.exists(), "old remote filename should be deleted");
    assert!(disc2_remote_file.exists(), "disc 2 track must remain untouched");

    let manifest_bytes = backend
        .read_bytes("Vivaldi - Four Seasons/aria-manifest.json")
        .await
        .expect("read manifest");
    let manifest = deserialize_manifest(std::str::from_utf8(&manifest_bytes).unwrap()).unwrap();
    assert_eq!(manifest.tracks.len(), 2, "manifest must not keep stale renamed track entry");
    assert_eq!(manifest.tracks[0].relative_file_name, "01 - La Primavera - I. Allegro.flac");
    assert_eq!(manifest.tracks[1].relative_file_name, "2-01 - Summer - I. Allegro.flac");

    let _ = tokio::fs::remove_dir_all(&temp_root).await;
}

#[tokio::test]
async fn test_sync_remote_library_falls_back_to_portable_directory_index() {
    use aria_domain::{AudioPropertiesSnapshot, RemoteBackendType, RemoteTarget, ScannedTrack};
    use aria_library::manifest::album_id_for_track;
    use aria_library::{export_portable_index, LibraryService};
    use aria_remote_storage::{sync_remote_library, RemoteCacheManager};
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::sync::Arc;

    let temp_root = std::env::temp_dir().join(format!(
        "aria_remote_portable_index_test_{}",
        std::process::id()
    ));
    let _ = tokio::fs::remove_dir_all(&temp_root).await;

    let remote_dir = temp_root.join("uploaded_music_folder");
    let art_cache_dir = temp_root.join("art_cache");
    let audio_cache_dir = temp_root.join("audio_cache");

    let bach_d1 = remote_dir.join("Bach").join("Goldberg").join("Disc 1");
    let bach_d2 = remote_dir.join("Bach").join("Goldberg").join("Disc 2");
    let mozart_dir = remote_dir.join("Mozart").join("Requiem");
    tokio::fs::create_dir_all(&bach_d1).await.unwrap();
    tokio::fs::create_dir_all(&bach_d2).await.unwrap();
    tokio::fs::create_dir_all(&mozart_dir).await.unwrap();

    let t1_path = bach_d1.join("01 - Aria.flac");
    let t2_path = bach_d2.join("01 - Variation 16.flac");
    let t3_path = mozart_dir.join("01 - Introitus.flac");
    let cover_path = remote_dir.join("Bach").join("Goldberg").join("cover.jpg");
    let jpeg_bytes = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];

    tokio::fs::write(&t1_path, b"BACH DISC 1 FLAC BYTES").await.unwrap();
    tokio::fs::write(&t2_path, b"BACH DISC 2 FLAC BYTES").await.unwrap();
    tokio::fs::write(&t3_path, b"MOZART REQUIEM FLAC BYTES").await.unwrap();
    tokio::fs::write(&cover_path, jpeg_bytes).await.unwrap();

    let make_local = |p: &std::path::Path,
                      album: &str,
                      title: &str,
                      composer: &str,
                      art: Option<&std::path::Path>| ScannedTrack {
        id: p.to_string_lossy().into_owned(),
        path: p.to_string_lossy().into_owned(),
        file_name: p.file_name().unwrap().to_string_lossy().into_owned(),
        album_art_path: art.map(|a| a.to_string_lossy().into_owned()),
        file_size_bytes: None,
        modified_unix_secs: None,
        audio: AudioPropertiesSnapshot {
            format: "FLAC".into(),
            duration_ms: 200_000,
            sample_rate: Some(96_000),
            bit_depth: Some(24),
            channels: Some(2),
        },
        raw_tags: BTreeMap::from([
            ("ALBUM".into(), vec![album.into()]),
            ("TITLE".into(), vec![title.into()]),
            ("COMPOSER".into(), vec![composer.into()]),
            ("CUSTOM_LABEL".into(), vec!["Harmonia Mundi".into()]),
        ]),
        mapped_fields: BTreeMap::new(),
    };

    let local_tracks = vec![
        make_local(
            &t1_path,
            "Goldberg Variations",
            "Aria, BWV 988",
            "Johann Sebastian Bach",
            Some(&cover_path),
        ),
        make_local(
            &t2_path,
            "Goldberg Variations",
            "Variation 16, BWV 988",
            "Johann Sebastian Bach",
            Some(&cover_path),
        ),
        make_local(
            &t3_path,
            "Requiem",
            "Introitus, K. 626",
            "Wolfgang Amadeus Mozart",
            None,
        ),
    ];

    // Export ONLY _aria_index/index.json.gz + _aria_index/art/ (no aria-library-index.json)
    export_portable_index(&remote_dir, &local_tracks).expect("export portable index");
    assert!(!remote_dir.join("aria-library-index.json").exists());

    let backend = Arc::new(FilesystemBackend::new(&remote_dir));
    let target = RemoteTarget {
        id: "gdrive_portable".into(),
        name: "Google Drive Music".into(),
        backend_type: RemoteBackendType::Filesystem,
        storage_limit_bytes: None,
        is_enabled: true,
        config_json: "{}".into(),
    };

    let first_sync = sync_remote_library(
        backend.clone(),
        &target,
        &art_cache_dir,
        &HashSet::new(),
        &HashSet::new(),
        None,
        &HashMap::new(),
        None,
    )
    .await
    .expect("portable index remote sync should succeed");

    assert_eq!(first_sync.synced_tracks.len(), 3);
    assert_eq!(first_sync.new_tracks_count, 3);
    assert_eq!(first_sync.new_albums_count, 2);
    assert!(first_sync.master_index_updated_at.is_some());

    let bach_tracks: Vec<&ScannedTrack> = first_sync
        .synced_tracks
        .iter()
        .filter(|t| t.path.contains("/Bach/Goldberg/"))
        .collect();
    assert_eq!(bach_tracks.len(), 2);
    assert_eq!(
        bach_tracks[0].mapped_fields.get("album_path"),
        Some(&vec!["Bach/Goldberg".to_string()])
    );
    assert_eq!(
        bach_tracks[1].mapped_fields.get("album_path"),
        Some(&vec!["Bach/Goldberg".to_string()])
    );
    assert_eq!(
        album_id_for_track(bach_tracks[0]),
        album_id_for_track(bach_tracks[1]),
        "multi-disc portable remote tracks must collapse into the same album ID"
    );
    assert_eq!(
        bach_tracks[0].mapped_fields.get("catalog"),
        Some(&vec!["BWV 988".to_string()])
    );
    assert_eq!(bach_tracks[0].album_art_path, bach_tracks[1].album_art_path);
    let cached_art = bach_tracks[0]
        .album_art_path
        .as_deref()
        .expect("cached cover art path");
    assert!(std::path::Path::new(cached_art).is_file());

    // Verify LRU playback cache downloads the synced portable track cleanly
    let cache_mgr = RemoteCacheManager::new(audio_cache_dir, 1);
    let rel_path = bach_tracks[0]
        .path
        .strip_prefix("remote://gdrive_portable/")
        .expect("remote prefix");
    let cached_audio = cache_mgr
        .get_or_download_track(backend.as_ref(), rel_path, &bach_tracks[0].id, None, &[])
        .await
        .expect("get_or_download_track should download portable-index remote track");
    assert_eq!(
        tokio::fs::read(&cached_audio).await.unwrap(),
        b"BACH DISC 1 FLAC BYTES"
    );

    // Merge into LibraryService with a custom field mapping and confirm raw_tags remap cleanly
    let service = LibraryService::new();
    let mut custom_mappings = service.snapshot().await.field_mappings;
    custom_mappings.push(aria_domain::LibraryFieldMapping {
        format: "DEFAULT".into(),
        key: "label".into(),
        label: "Record Label".into(),
        tag_priorities: vec!["CUSTOM_LABEL".into()],
    });
    service.set_field_mappings(custom_mappings).await;
    let merged = service
        .merge_remote_tracks(first_sync.synced_tracks.clone())
        .await;
    let merged_bach = merged
        .tracks
        .iter()
        .find(|t| t.id == bach_tracks[0].id)
        .expect("merged bach track");
    assert_eq!(
        merged_bach.mapped_fields.get("label"),
        Some(&vec!["Harmonia Mundi".to_string()])
    );
    assert_eq!(
        merged_bach.mapped_fields.get("album_path"),
        Some(&vec!["Bach/Goldberg".to_string()])
    );

    // Second sync with unchanged generated_at must early exit
    let existing_ids: HashSet<String> = merged.tracks.iter().map(|t| t.id.clone()).collect();
    let second_sync = sync_remote_library(
        backend.clone(),
        &target,
        &art_cache_dir,
        &existing_ids,
        &first_sync.valid_remote_folders,
        first_sync.master_index_updated_at.as_deref(),
        &HashMap::new(),
        None,
    )
    .await
    .expect("second sync should early exit");
    assert!(second_sync.synced_tracks.is_empty());
    assert_eq!(second_sync.new_tracks_count, 0);

    // Remove Mozart from the portable index and re-sync -> pruning removes Mozart cleanly
    std::thread::sleep(std::time::Duration::from_millis(10));
    export_portable_index(&remote_dir, &local_tracks[..2]).expect("re-export without mozart");
    let third_sync = sync_remote_library(
        backend.clone(),
        &target,
        &art_cache_dir,
        &existing_ids,
        &first_sync.valid_remote_folders,
        first_sync.master_index_updated_at.as_deref(),
        &HashMap::new(),
        None,
    )
    .await
    .expect("third sync after deletion");
    assert_eq!(third_sync.synced_tracks.len(), 2);

    let (after_prune, removed_ids) = service
        .prune_remote_tracks_not_in_folders(&target.id, &third_sync.valid_remote_folders)
        .await;
    assert_eq!(removed_ids.len(), 1);
    assert_eq!(after_prune.tracks.len(), 2);

    let _ = tokio::fs::remove_dir_all(&temp_root).await;
}

#[tokio::test]
async fn test_upload_album_uses_artwork_checksum_and_fingerprint_precheck() {
    use aria_domain::{AudioPropertiesSnapshot, RemoteBackendType, RemoteTarget, ScannedTrack};
    use aria_remote_storage::{
        compute_local_album_precheck, read_remote_master_index, upload_album,
        upsert_master_index_summaries, RemoteFileRef, RemoteStorageBackend, RemoteStorageError,
        StorageStatus, StorageUsage, TransferProgress, UploadOptions,
    };
    use async_trait::async_trait;
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::sync::mpsc;

    struct CountingBackend {
        inner: FilesystemBackend,
        cover_reads: AtomicUsize,
        master_index_writes: AtomicUsize,
    }

    #[async_trait]
    impl RemoteStorageBackend for CountingBackend {
        fn provider_id(&self) -> &'static str {
            self.inner.provider_id()
        }
        async fn test_connection(&self) -> Result<StorageStatus, RemoteStorageError> {
            self.inner.test_connection().await
        }
        async fn get_storage_usage(&self) -> Result<StorageUsage, RemoteStorageError> {
            self.inner.get_storage_usage().await
        }
        async fn ensure_directory(&self, path: &str) -> Result<String, RemoteStorageError> {
            self.inner.ensure_directory(path).await
        }
        async fn upload_file(
            &self,
            local_path: &Path,
            remote_path: &str,
            progress: Option<mpsc::Sender<TransferProgress>>,
        ) -> Result<RemoteFileRef, RemoteStorageError> {
            self.inner.upload_file(local_path, remote_path, progress).await
        }
        async fn write_bytes(&self, remote_path: &str, data: &[u8]) -> Result<(), RemoteStorageError> {
            if remote_path == "aria-library-index.json" {
                self.master_index_writes.fetch_add(1, Ordering::SeqCst);
            }
            self.inner.write_bytes(remote_path, data).await
        }
        async fn read_bytes(&self, remote_path: &str) -> Result<Vec<u8>, RemoteStorageError> {
            if remote_path.ends_with("/cover.jpg") {
                self.cover_reads.fetch_add(1, Ordering::SeqCst);
            }
            self.inner.read_bytes(remote_path).await
        }
        async fn delete_file(&self, remote_path: &str) -> Result<(), RemoteStorageError> {
            self.inner.delete_file(remote_path).await
        }
        async fn delete_directory(&self, remote_path: &str) -> Result<(), RemoteStorageError> {
            self.inner.delete_directory(remote_path).await
        }
        async fn clear_all_data(&self) -> Result<(), RemoteStorageError> {
            self.inner.clear_all_data().await
        }
    }

    let temp_root = std::env::temp_dir().join(format!(
        "aria_fast_sync_opt_test_{}",
        std::process::id()
    ));
    let _ = tokio::fs::remove_dir_all(&temp_root).await;
    let lib_root = temp_root.join("lib");
    let remote_dir = temp_root.join("remote");
    let alb1_dir = lib_root.join("Bach").join("Partitas");
    let alb2_dir = lib_root.join("Haydn").join("Quartets");
    tokio::fs::create_dir_all(&alb1_dir).await.unwrap();
    tokio::fs::create_dir_all(&alb2_dir).await.unwrap();
    tokio::fs::create_dir_all(&remote_dir).await.unwrap();

    let t1_path = alb1_dir.join("01.flac");
    let t2_path = alb2_dir.join("01.flac");
    let cover1 = alb1_dir.join("cover.jpg");
    let cover2 = alb2_dir.join("cover.jpg");
    tokio::fs::write(&t1_path, b"BACH PARTITAS AUDIO").await.unwrap();
    tokio::fs::write(&t2_path, b"HAYDN QUARTETS AUDIO").await.unwrap();
    tokio::fs::write(&cover1, b"\xFF\xD8\xFF\xE0COVER1").await.unwrap();
    tokio::fs::write(&cover2, b"\xFF\xD8\xFF\xE0COVER2").await.unwrap();

    let make_track = |p: &Path, album: &str, title: &str, art: &Path| ScannedTrack {
        id: p.to_string_lossy().into_owned(),
        path: p.to_string_lossy().into_owned(),
        file_name: p.file_name().unwrap().to_string_lossy().into_owned(),
        album_art_path: Some(art.to_string_lossy().into_owned()),
        file_size_bytes: None,
        modified_unix_secs: None,
        audio: AudioPropertiesSnapshot {
            format: "FLAC".into(),
            duration_ms: 150_000,
            sample_rate: Some(44_100),
            bit_depth: Some(16),
            channels: Some(2),
        },
        raw_tags: BTreeMap::from([
            ("ALBUM".into(), vec![album.into()]),
            ("TITLE".into(), vec![title.into()]),
        ]),
        mapped_fields: BTreeMap::from([
            ("album".into(), vec![album.into()]),
            ("title".into(), vec![title.into()]),
            ("track_number".into(), vec!["1".into()]),
        ]),
    };

    let tracks1 = vec![make_track(&t1_path, "Partitas", "Partita No. 1", &cover1)];
    let tracks2 = vec![make_track(&t2_path, "Quartets", "Op. 76 No. 1", &cover2)];

    let backend = Arc::new(CountingBackend {
        inner: FilesystemBackend::new(&remote_dir),
        cover_reads: AtomicUsize::new(0),
        master_index_writes: AtomicUsize::new(0),
    });
    let target = RemoteTarget {
        id: "t_fast".into(),
        name: "Fast Sync".into(),
        backend_type: RemoteBackendType::Filesystem,
        storage_limit_bytes: None,
        is_enabled: true,
        config_json: "{}".into(),
    };

    let batch_opts = UploadOptions {
        compute_checksums: false,
        current_target_usage_bytes: 0,
        library_roots: vec![lib_root.to_string_lossy().into_owned()],
        defer_master_index_update: true,
    };

    // Upload 2 albums with deferred master index update, then flush ONCE
    let r1 = upload_album(backend.clone(), &target, "Partitas", &tracks1, batch_opts.clone(), None)
        .await
        .expect("upload album 1");
    let r2 = upload_album(backend.clone(), &target, "Quartets", &tracks2, batch_opts.clone(), None)
        .await
        .expect("upload album 2");
    assert_eq!(backend.master_index_writes.load(Ordering::SeqCst), 0);

    let batch_updates = vec![
        (r1.master_summary.clone().expect("summary 1"), r1.superseded_album_id),
        (r2.master_summary.clone().expect("summary 2"), r2.superseded_album_id),
    ];
    upsert_master_index_summaries(backend.as_ref(), &batch_updates)
        .await
        .expect("batch flush master index");
    assert_eq!(
        backend.master_index_writes.load(Ordering::SeqCst),
        1,
        "2-album batch must write aria-library-index.json exactly once"
    );

    // 1. Verify compute_local_album_precheck matches MasterAlbumSummary.content_fingerprint identically
    let remote_index = read_remote_master_index(backend.as_ref())
        .await
        .expect("read master index")
        .expect("master index exists");
    let precheck1 = compute_local_album_precheck(
        "Partitas",
        &tracks1,
        &[lib_root.to_string_lossy().into_owned()],
    )
    .expect("precheck 1");
    let remote_s1 = remote_index
        .albums
        .iter()
        .find(|a| a.relative_folder == precheck1.relative_folder)
        .expect("remote summary 1");
    assert_eq!(
        remote_s1.content_fingerprint.as_deref(),
        Some(precheck1.content_fingerprint.as_str()),
        "local precheck fingerprint must match remote MasterAlbumSummary fingerprint"
    );

    // 2. Verify re-running upload_album on an already-synced album performs ZERO cover.jpg downloads
    backend.cover_reads.store(0, Ordering::SeqCst);
    let r1_recheck = upload_album(backend.clone(), &target, "Partitas", &tracks1, batch_opts, None)
        .await
        .expect("recheck album 1");
    assert_eq!(r1_recheck.new_tracks_uploaded, 0);
    assert!(!r1_recheck.metadata_updated);
    assert_eq!(
        backend.cover_reads.load(Ordering::SeqCst),
        0,
        "unchanged cover.jpg must be skipped via artwork_checksum_sha256 without downloading"
    );

    // 3. Verify modifying cover bytes changes local precheck fingerprint immediately
    tokio::fs::write(&cover1, b"\xFF\xD8\xFF\xE0COVER1_UPDATED").await.unwrap();
    let precheck1_changed = compute_local_album_precheck(
        "Partitas",
        &tracks1,
        &[lib_root.to_string_lossy().into_owned()],
    )
    .expect("precheck 1 after cover edit");
    assert_ne!(
        precheck1_changed.content_fingerprint,
        precheck1.content_fingerprint,
        "changing cover art must invalidate album content_fingerprint"
    );

    let _ = tokio::fs::remove_dir_all(&temp_root).await;
}

#[tokio::test]
async fn test_sync_remote_playlists_falls_back_to_portable_playlists_index() {
    use aria_domain::{
        AudioPropertiesSnapshot, Playlist, PortablePlaylistEntry, PortablePlaylistTrackEntry,
        PortablePlaylistsIndex, RemoteBackendType, RemoteTarget, ScannedTrack,
        PORTABLE_INDEX_VERSION,
    };
    use aria_library::{
        export_portable_index, export_portable_playlists,
        portable_index::{portable_playlists_gz_path, portable_playlists_json_path},
    };
    use aria_remote_storage::{sync_remote_library, sync_remote_playlists};
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::sync::Arc;

    let temp_root = std::env::temp_dir().join(format!(
        "aria_remote_portable_pl_test_{}",
        std::process::id()
    ));
    let _ = tokio::fs::remove_dir_all(&temp_root).await;
    let remote_dir = temp_root.join("remote_root");
    let art_cache_dir = temp_root.join("art_cache");
    let album_dir = remote_dir.join("Bach").join("Goldberg");
    tokio::fs::create_dir_all(&album_dir).await.unwrap();
    tokio::fs::create_dir_all(&art_cache_dir).await.unwrap();

    let t1_path = album_dir.join("01 Aria.flac");
    let t2_path = album_dir.join("02 Var 1.flac");
    tokio::fs::write(&t1_path, b"ARIA FLAC").await.unwrap();
    tokio::fs::write(&t2_path, b"VAR1 FLAC").await.unwrap();

    let make_track = |p: &std::path::Path, title: &str| ScannedTrack {
        id: p.to_string_lossy().into_owned(),
        path: p.to_string_lossy().into_owned(),
        file_name: p.file_name().unwrap().to_string_lossy().into_owned(),
        album_art_path: None,
        file_size_bytes: None,
        modified_unix_secs: None,
        audio: AudioPropertiesSnapshot {
            format: "FLAC".into(),
            duration_ms: 210_000,
            sample_rate: Some(96_000),
            bit_depth: Some(24),
            channels: Some(2),
        },
        raw_tags: BTreeMap::from([
            ("ALBUM".into(), vec!["Goldberg Variations".into()]),
            ("TITLE".into(), vec![title.into()]),
            ("COMPOSER".into(), vec!["Johann Sebastian Bach".into()]),
        ]),
        mapped_fields: BTreeMap::from([
            ("album".into(), vec!["Goldberg Variations".into()]),
            ("title".into(), vec![title.into()]),
            ("composer".into(), vec!["Johann Sebastian Bach".into()]),
        ]),
    };

    let t1 = make_track(&t1_path, "Aria, BWV 988");
    let t2 = make_track(&t2_path, "Variation 1");
    let local_tracks = vec![t1.clone(), t2.clone()];

    let local_playlists = vec![Playlist {
        id: "favorites".into(),
        name: "Favorites".into(),
        collage_seed: 42,
        track_ids: vec![t1.id.clone(), t2.id.clone()],
        created_at: Some("2026-12-14T11:00:00Z".into()),
    }];

    // Export ONLY _aria_index/index.json.gz and _aria_index/playlists.json.gz
    export_portable_index(&remote_dir, &local_tracks).expect("export portable index");
    export_portable_playlists(&remote_dir, &local_tracks, &local_playlists)
        .expect("export portable playlists");
    assert!(!remote_dir.join("aria-library-index.json").exists());
    assert!(!remote_dir.join("aria-playlists-index.json").exists());
    assert!(portable_playlists_gz_path(&remote_dir).is_file());

    let backend = Arc::new(FilesystemBackend::new(&remote_dir));
    let target = RemoteTarget {
        id: "gdrive_ro".into(),
        name: "Work ReadOnly Drive".into(),
        backend_type: RemoteBackendType::Filesystem,
        storage_limit_bytes: None,
        is_enabled: true,
        config_json: "{}".into(),
    };

    let lib_sync = sync_remote_library(
        backend.clone(),
        &target,
        &art_cache_dir,
        &HashSet::new(),
        &HashSet::new(),
        None,
        &HashMap::new(),
        None,
    )
    .await
    .expect("portable library sync");
    assert_eq!(lib_sync.synced_tracks.len(), 2);

    let synced_playlists = sync_remote_playlists(backend.clone(), &target)
        .await
        .expect("portable playlists sync");
    assert_eq!(synced_playlists.len(), 1);
    let fav = &synced_playlists[0];
    assert_eq!(fav.playlist_id, "favorites");
    assert_eq!(fav.name, "Favorites");
    assert_eq!(fav.collage_seed, 42);
    assert_eq!(fav.tracks.len(), 2);

    // Every synced playlist track's deterministic pidx_ track_id and relative_path must match
    // the corresponding synced remote track 1:1.
    let lib_by_id: HashMap<&str, &ScannedTrack> = lib_sync
        .synced_tracks
        .iter()
        .map(|t| (t.id.as_str(), t))
        .collect();
    for rpt in &fav.tracks {
        let matched = lib_by_id
            .get(rpt.track_id.as_str())
            .expect("playlist track_id must match synced portable track ID");
        assert_eq!(
            matched.path,
            format!("remote://{}/{}", target.id, rpt.relative_path)
        );
    }

    // Remove playlists.json.gz and test plain playlists.json fallback + unsafe path rejection
    tokio::fs::remove_file(portable_playlists_gz_path(&remote_dir))
        .await
        .unwrap();
    let plain_payload = PortablePlaylistsIndex {
        version: PORTABLE_INDEX_VERSION,
        generated_at: "2026-12-14T12:00:00Z".into(),
        playlists: vec![PortablePlaylistEntry {
            id: "plain_pl".into(),
            name: "Plain Fallback".into(),
            collage_seed: 3,
            created_at: None,
            updated_at: "2026-12-14T12:00:00Z".into(),
            tracks: vec![
                PortablePlaylistTrackEntry {
                    relative_path: "../traversal.flac".into(),
                    title: "Bad".into(),
                    composer: None,
                    album: None,
                    duration_ms: 1000,
                },
                PortablePlaylistTrackEntry {
                    relative_path: "Bach/Goldberg/01 Aria.flac".into(),
                    title: "Aria, BWV 988".into(),
                    composer: Some("Johann Sebastian Bach".into()),
                    album: Some("Goldberg Variations".into()),
                    duration_ms: 210_000,
                },
            ],
        }],
    };
    tokio::fs::write(
        portable_playlists_json_path(&remote_dir),
        serde_json::to_vec(&plain_payload).unwrap(),
    )
    .await
    .unwrap();

    let plain_synced = sync_remote_playlists(backend.clone(), &target)
        .await
        .expect("plain playlists.json fallback sync");
    assert_eq!(plain_synced.len(), 1);
    assert_eq!(plain_synced[0].playlist_id, "plain_pl");
    assert_eq!(plain_synced[0].tracks.len(), 1);
    assert_eq!(
        plain_synced[0].tracks[0].relative_path,
        "Bach/Goldberg/01 Aria.flac"
    );
    assert!(
        lib_by_id.contains_key(plain_synced[0].tracks[0].track_id.as_str()),
        "plain fallback track_id must match synced library track_id"
    );

    let _ = tokio::fs::remove_dir_all(&temp_root).await;
}
