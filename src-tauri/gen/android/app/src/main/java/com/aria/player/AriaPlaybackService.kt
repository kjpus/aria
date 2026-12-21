package com.aria.player

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.media.AudioAttributes
import android.media.AudioDeviceCallback
import android.media.AudioDeviceInfo
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.os.IBinder
import android.os.PowerManager
import android.os.SystemClock
import android.provider.MediaStore
import android.support.v4.media.MediaBrowserCompat
import android.support.v4.media.MediaDescriptionCompat
import android.support.v4.media.MediaMetadataCompat
import android.support.v4.media.session.MediaSessionCompat
import android.support.v4.media.session.PlaybackStateCompat
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.media.MediaBrowserServiceCompat
import androidx.media.app.NotificationCompat as MediaNotificationCompat
import androidx.media.session.MediaButtonReceiver
import androidx.media.utils.MediaConstants
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicLong

class AriaPlaybackService : MediaBrowserServiceCompat() {
    companion object {
        private const val TAG = "AriaPlaybackService"
        private const val NOTIFICATION_ID = 40401
        private const val CHANNEL_ID = "aria_playback_channel_v4"

        const val MEDIA_ID_ROOT = "root"
        const val MEDIA_ID_RECENT = "recent"
        const val MEDIA_ID_QUEUE = "queue"
        const val MEDIA_ID_ALBUMS = "albums"
        const val MEDIA_ID_PLAYLISTS = "playlists"
        const val MEDIA_ID_COMPOSERS = "composers"

        private const val EXTRA_SEARCH_SUPPORTED = "android.media.browse.SEARCH_SUPPORTED"
        private const val EXTRA_CONTENT_STYLE_SUPPORTED = "android.media.browse.CONTENT_STYLE_SUPPORTED"
        private const val ANDROID_AUTO_PACKAGE = "com.google.android.projection.gearhead"
        private const val CUSTOM_ACTION_SHUFFLE = "com.aria.player.custom.SHUFFLE_QUEUE"
        private const val CUSTOM_ACTION_RESTORE_ORDER = "com.aria.player.custom.RESTORE_ORDER"
        private const val ACTION_MEDIA_RANDOM_100 = "action:random_100"
        private const val RANDOM_TRACK_COUNT = 100

        const val ACTION_START = "com.aria.player.action.START"
        const val ACTION_UPDATE = "com.aria.player.action.UPDATE"
        const val ACTION_STOP = "com.aria.player.action.STOP"
        const val ACTION_PLAY_PAUSE = "com.aria.player.action.PLAY_PAUSE"
        const val ACTION_PREVIOUS = "com.aria.player.action.PREVIOUS"
        const val ACTION_NEXT = "com.aria.player.action.NEXT"
        const val ACTION_VOLUME_DOWN = "com.aria.player.action.VOLUME_DOWN"
        const val ACTION_VOLUME_UP = "com.aria.player.action.VOLUME_UP"

        const val EXTRA_TITLE = "extra_title"
        const val EXTRA_ARTIST = "extra_artist"
        const val EXTRA_AUDIO_SPEC = "extra_audio_spec"
        const val EXTRA_IS_PLAYING = "extra_is_playing"

        @Volatile
        var instance: AriaPlaybackService? = null
            private set

        @Volatile
        var isServiceRunning = false
            private set

        @Volatile
        var isAndroidAutoConnected = false
            private set

        private val backgroundExecutor = Executors.newSingleThreadExecutor()
        private val nowPlayingExecutor = Executors.newSingleThreadExecutor()

        init {
            try {
                System.loadLibrary("aria_tauri")
            } catch (e: UnsatisfiedLinkError) {
                Log.w(TAG, "libaria_tauri already loaded or pending", e)
            }
        }

        @JvmStatic
        external fun nativeRegisterContext(context: Context)

        @JvmStatic
        external fun nativeLogDiagnostic(level: Int, subsystem: String, message: String)

        @JvmStatic
        fun logDiagnostic(level: Int, subsystem: String, message: String) {
            try {
                nativeLogDiagnostic(level, subsystem, message)
            } catch (_: Throwable) {
                when (level) {
                    4 -> Log.e("Aria:$subsystem", message)
                    3 -> Log.w("Aria:$subsystem", message)
                    2 -> Log.i("Aria:$subsystem", message)
                    else -> Log.d("Aria:$subsystem", message)
                }
            }
        }

        // Automotive native functions
        @JvmStatic
        external fun nativeAutoEnsureAppCore(context: Context)

        @JvmStatic
        external fun nativeAutoGetQueue(): String

        @JvmStatic
        external fun nativeAutoGetAlbums(): String

        @JvmStatic
        external fun nativeAutoGetAlbumTracks(albumId: String): String

        @JvmStatic
        external fun nativeAutoGetPlaylists(): String

        @JvmStatic
        external fun nativeAutoGetPlaylistTracks(playlistId: String): String

        @JvmStatic
        external fun nativeAutoGetComposers(): String

        @JvmStatic
        external fun nativeAutoGetComposerAlbums(composer: String): String

        @JvmStatic
        external fun nativeAutoPlay()

        @JvmStatic
        external fun nativeAutoPause()

        @JvmStatic
        external fun nativeAutoPlayPause()

        @JvmStatic
        external fun nativeAutoNext()

        @JvmStatic
        external fun nativeAutoPrevious()

        @JvmStatic
        external fun nativeAutoStop()

        @JvmStatic
        external fun nativeAutoSeekTo(positionMs: Long)

        @JvmStatic
        external fun nativeAutoPlayQueueIndex(index: Int)

        @JvmStatic
        external fun nativeAutoPlayAlbum(albumId: String)

        @JvmStatic
        external fun nativeAutoPlayPlaylist(playlistId: String)

        @JvmStatic
        external fun nativeAutoPlayTrack(trackId: String, albumId: String?)

        @JvmStatic
        external fun nativeAutoPlayFromSearch(query: String)

        @JvmStatic
        external fun nativeAutoGetRecent(): String

        @JvmStatic
        external fun nativeAutoSearch(query: String): String

        @JvmStatic
        external fun nativeAutoPlayPlaylistTrack(playlistId: String, trackId: String)

        @JvmStatic
        external fun nativeAutoShuffleQueue()

        @JvmStatic
        external fun nativeAutoRestoreQueueOrder()

        @JvmStatic
        external fun nativeAutoShufflePlaylist(playlistId: String)

        @JvmStatic
        external fun nativeAutoPlayRandomTracks(count: Int)

        @JvmStatic
        external fun nativeAutoGetNowPlaying(): String?

        @JvmStatic
        fun hasExternalAudioOutput(context: Context): Boolean {
            if (AriaBitPerfectPlayer.isCarModeActive(context)) return true
            val am = context.getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return false
            val devices = am.getDevices(AudioManager.GET_DEVICES_OUTPUTS)
            return devices.any { d ->
                when (d.type) {
                    AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
                    AudioDeviceInfo.TYPE_BLUETOOTH_SCO,
                    AudioDeviceInfo.TYPE_BLE_HEADSET,
                    AudioDeviceInfo.TYPE_BLE_SPEAKER,
                    AudioDeviceInfo.TYPE_BLE_BROADCAST,
                    AudioDeviceInfo.TYPE_USB_DEVICE,
                    AudioDeviceInfo.TYPE_USB_HEADSET,
                    AudioDeviceInfo.TYPE_USB_ACCESSORY,
                    AudioDeviceInfo.TYPE_WIRED_HEADSET,
                    AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
                    AudioDeviceInfo.TYPE_HEARING_AID,
                    AudioDeviceInfo.TYPE_LINE_ANALOG,
                    AudioDeviceInfo.TYPE_LINE_DIGITAL,
                    AudioDeviceInfo.TYPE_AUX_LINE,
                    AudioDeviceInfo.TYPE_REMOTE_SUBMIX,
                    AudioDeviceInfo.TYPE_BUS -> true
                    else -> false
                }
            }
        }

        @JvmStatic
        fun onAudioReroutedToSpeaker() {
            instance?.handleAudioBecomingNoisy()
        }

        @JvmStatic
        fun startPlayback(context: Context, title: String?, artist: String?) {
            startPlayback(context, title, artist, null)
        }

        @JvmStatic
        fun startPlayback(context: Context, title: String?, artist: String?, audioSpec: String?) {
            val intent = Intent(context, AriaPlaybackService::class.java).apply {
                action = ACTION_START
                putExtra(EXTRA_TITLE, title)
                putExtra(EXTRA_ARTIST, artist)
                putExtra(EXTRA_AUDIO_SPEC, audioSpec)
                putExtra(EXTRA_IS_PLAYING, true)
            }
            try {
                val alreadyForeground = instance?.hasEnteredForeground == true
                if (isServiceRunning && alreadyForeground) {
                    context.startService(intent)
                } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    try {
                        context.startForegroundService(intent)
                    } catch (e: Exception) {
                        Log.w(TAG, "startForegroundService rejected, attempting startService", e)
                        context.startService(intent)
                    }
                } else {
                    context.startService(intent)
                }
            } catch (e: Exception) {
                Log.e(TAG, "Failed to start AriaPlaybackService", e)
            }
        }

        @JvmStatic
        fun updatePlayback(context: Context, title: String?, artist: String?, isPlaying: Boolean) {
            updatePlayback(context, title, artist, null, isPlaying)
        }

        @JvmStatic
        fun updatePlayback(context: Context, title: String?, artist: String?, audioSpec: String?, isPlaying: Boolean) {
            val intent = Intent(context, AriaPlaybackService::class.java).apply {
                action = ACTION_UPDATE
                putExtra(EXTRA_TITLE, title)
                putExtra(EXTRA_ARTIST, artist)
                putExtra(EXTRA_AUDIO_SPEC, audioSpec)
                putExtra(EXTRA_IS_PLAYING, isPlaying)
            }
            try {
                if (isServiceRunning) {
                    context.startService(intent)
                } else if (isPlaying) {
                    startPlayback(context, title, artist, audioSpec)
                }
            } catch (e: Exception) {
                Log.e(TAG, "Failed to update AriaPlaybackService", e)
            }
        }

        @JvmStatic
        fun stopPlayback(context: Context) {
            val intent = Intent(context, AriaPlaybackService::class.java).apply {
                action = ACTION_STOP
            }
            try {
                context.startService(intent)
            } catch (e: Exception) {
                Log.e(TAG, "Failed to stop AriaPlaybackService", e)
            }
        }

        @JvmStatic
        fun refreshNowPlaying() {
            instance?.syncWithNowPlaying()
        }

        fun loadArtworkBitmap(path: String?, maxDimension: Int = 384): Bitmap? {
            if (path.isNullOrBlank()) return null
            return try {
                val file = File(path)
                if (!file.exists() || !file.canRead()) return null
                val boundsOptions = BitmapFactory.Options().apply { inJustDecodeBounds = true }
                BitmapFactory.decodeFile(path, boundsOptions)
                val origWidth = boundsOptions.outWidth
                val origHeight = boundsOptions.outHeight
                if (origWidth <= 0 || origHeight <= 0) return null

                var sampleSize = 1
                while (origWidth / (sampleSize * 2) >= maxDimension && origHeight / (sampleSize * 2) >= maxDimension) {
                    sampleSize *= 2
                }
                val decodeOptions = BitmapFactory.Options().apply {
                    inSampleSize = sampleSize
                    inPreferredConfig = Bitmap.Config.RGB_565
                }
                BitmapFactory.decodeFile(path, decodeOptions)
            } catch (e: Throwable) {
                Log.w(TAG, "Failed to decode artwork from $path", e)
                null
            }
        }
    }

    private var wakeLock: PowerManager.WakeLock? = null
    private var wifiLock: WifiManager.WifiLock? = null
    private var mediaSession: MediaSessionCompat? = null
    private var currentTitle: String = "Aria"
    private var currentArtist: String = ""
    private var currentWorkTitle: String = ""
    private var currentMovementTitle: String = ""
    private var currentRow3Credits: String = ""
    private var currentAlbum: String = ""
    private var currentAudioSpec: String = ""
    private var currentPositionMs: Long = 0L
    private var currentDurationMs: Long = 0L
    private var currentActiveQueueIndex: Int = -1
    private var currentArtworkPath: String? = null
    private var currentCachedArtBitmap: Bitmap? = null
    private var isPlaying: Boolean = false
    private var isQueueShuffled: Boolean = false
    private var hasEnteredForeground: Boolean = false
    private var noisyReceiverRegistered = false
    private var audioDeviceCallback: AudioDeviceCallback? = null
    private var audioFocusRequest: AudioFocusRequest? = null
    private var hasAudioFocus: Boolean = false
    private var resumeOnFocusGain: Boolean = false
    private val mainHandler = android.os.Handler(android.os.Looper.getMainLooper())
    private var titleScrollOffset: Int = 0
    private var titleScrollTargetTitle: String = ""
    private var titleScrollScheduled: Boolean = false
    private var isTitleScrollEnabled: Boolean = true
    private val nowPlayingSyncSeq = AtomicLong(0L)
    private var pendingFormattedTitle: String? = null
    private var pendingSyncRetries: Int = 0

    private val pendingSyncRetryRunnable = Runnable {
        if (pendingFormattedTitle != null) {
            syncWithNowPlaying()
        }
    }

    private val pendingMetadataFallbackRunnable = Runnable {
        if (pendingFormattedTitle != null) {
            Log.w(TAG, "Timed out waiting for formatted metadata for '$pendingFormattedTitle'; falling back")
            pendingFormattedTitle = null
            pendingSyncRetries = 0
            updateSessionAndNotification()
        }
    }

    private fun clearPendingFormattedSync() {
        mainHandler.removeCallbacks(pendingMetadataFallbackRunnable)
        mainHandler.removeCallbacks(pendingSyncRetryRunnable)
        pendingFormattedTitle = null
        pendingSyncRetries = 0
    }

    private fun activeRow1Title(carMode: Boolean): String =
        AutoTitleFormatter.resolveRow1AndRow2(
            currentWorkTitle,
            currentMovementTitle,
            currentTitle,
            carMode
        ).row1

    private val titleScrollRunnable = object : Runnable {
        override fun run() {
            val carMode = AriaBitPerfectPlayer.isCarModeActive(this@AriaPlaybackService)
            val row1Title = activeRow1Title(carMode)
            if (!isPlaying || !AutoTitleFormatter.shouldScrollTitle(row1Title, carMode, isTitleScrollEnabled)) {
                stopTitleScroll(resetOffset = !carMode || !isTitleScrollEnabled)
                return
            }
            val loopLen = AutoTitleFormatter.loopLength(row1Title)
            if (loopLen <= 0) {
                stopTitleScroll(resetOffset = true)
                return
            }
            titleScrollOffset = (titleScrollOffset + 1) % loopLen
            pushSessionMetadata()
            val delayMs = if (titleScrollOffset == 0) {
                AutoTitleFormatter.INITIAL_HOLD_MS
            } else {
                AutoTitleFormatter.STEP_MS
            }
            mainHandler.postDelayed(this, delayMs)
        }
    }

    private fun stopTitleScroll(resetOffset: Boolean = false) {
        mainHandler.removeCallbacks(titleScrollRunnable)
        titleScrollScheduled = false
        if (resetOffset) {
            titleScrollOffset = 0
            titleScrollTargetTitle = ""
        }
    }

    private fun syncTitleScrollSchedule() {
        val carMode = AriaBitPerfectPlayer.isCarModeActive(this)
        val row1Title = activeRow1Title(carMode)
        val shouldScroll = isPlaying && AutoTitleFormatter.shouldScrollTitle(
            row1Title,
            carMode,
            isTitleScrollEnabled
        )
        if (!shouldScroll) {
            stopTitleScroll(resetOffset = !carMode || !isTitleScrollEnabled || row1Title != titleScrollTargetTitle)
            return
        }
        if (row1Title != titleScrollTargetTitle) {
            mainHandler.removeCallbacks(titleScrollRunnable)
            titleScrollTargetTitle = row1Title
            titleScrollOffset = 0
            titleScrollScheduled = true
            mainHandler.postDelayed(titleScrollRunnable, AutoTitleFormatter.INITIAL_HOLD_MS)
        } else if (!titleScrollScheduled) {
            titleScrollScheduled = true
            mainHandler.postDelayed(titleScrollRunnable, AutoTitleFormatter.STEP_MS)
        }
    }

    private val audioFocusChangeListener = AudioManager.OnAudioFocusChangeListener { focusChange ->
        when (focusChange) {
            AudioManager.AUDIOFOCUS_GAIN -> {
                Log.i(TAG, "AudioFocus gained (resumeOnFocusGain=$resumeOnFocusGain)")
                hasAudioFocus = true
                AriaBitPerfectPlayer.setDuckingVolume(1.0f)
                if (resumeOnFocusGain) {
                    resumeOnFocusGain = false
                    triggerPlay()
                }
            }
            AudioManager.AUDIOFOCUS_LOSS -> {
                Log.i(TAG, "AudioFocus lost permanently -> pausing playback")
                hasAudioFocus = false
                resumeOnFocusGain = false
                if (isPlaying) {
                    triggerPause()
                }
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
                Log.i(TAG, "AudioFocus lost transiently -> pausing playback")
                hasAudioFocus = false
                if (isPlaying) {
                    resumeOnFocusGain = true
                    triggerPause()
                }
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
                Log.i(TAG, "AudioFocus transient duck -> lowering volume")
                AriaBitPerfectPlayer.setDuckingVolume(0.2f)
            }
        }
    }

    private fun requestAudioFocus(): Boolean {
        if (hasAudioFocus) return true
        val am = getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return true
        return try {
            val attrs = AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                .build()
            val req = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                .setAudioAttributes(attrs)
                .setAcceptsDelayedFocusGain(true)
                .setWillPauseWhenDucked(false)
                .setOnAudioFocusChangeListener(audioFocusChangeListener, mainHandler)
                .build()
            audioFocusRequest = req
            val result = am.requestAudioFocus(req)
            hasAudioFocus = (result == AudioManager.AUDIOFOCUS_REQUEST_GRANTED)
            if (result == AudioManager.AUDIOFOCUS_REQUEST_DELAYED) {
                resumeOnFocusGain = true
            }
            hasAudioFocus
        } catch (e: Exception) {
            Log.w(TAG, "requestAudioFocus failed", e)
            true
        }
    }

    private fun abandonAudioFocus() {
        val am = getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return
        try {
            audioFocusRequest?.let { am.abandonAudioFocusRequest(it) }
        } catch (e: Exception) {
            Log.w(TAG, "abandonAudioFocus failed", e)
        } finally {
            audioFocusRequest = null
            hasAudioFocus = false
            resumeOnFocusGain = false
        }
    }

    private val noisyReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            if (intent?.action == AudioManager.ACTION_AUDIO_BECOMING_NOISY) {
                Log.i(TAG, "ACTION_AUDIO_BECOMING_NOISY received -> stopping playback")
                handleAudioBecomingNoisy()
            }
        }
    }

    override fun onCreate() {
        super.onCreate()
        instance = this
        isServiceRunning = true

        try {
            nativeRegisterContext(applicationContext)
        } catch (e: Throwable) {
            Log.w(TAG, "nativeRegisterContext failed", e)
        }

        createNotificationChannel()
        initMediaSession()
        sessionToken = mediaSession?.sessionToken

        registerNoisyReceiver()
        registerAudioDeviceCallback()

        // Initialize Rust AppCore and initial now-playing snapshot off the Main Thread to avoid ANRs
        backgroundExecutor.execute {
            try {
                nativeAutoEnsureAppCore(applicationContext)
            } catch (e: Throwable) {
                Log.w(TAG, "nativeAutoEnsureAppCore failed", e)
            }
            syncWithNowPlaying()
        }

        Log.i(TAG, "AriaPlaybackService created as MediaBrowserService")
    }

    override fun onBind(intent: Intent?): IBinder? {
        if (SERVICE_INTERFACE == intent?.action) {
            return super.onBind(intent)
        }
        return super.onBind(intent)
    }

    override fun onGetRoot(clientPackageName: String, clientUid: Int, rootHints: Bundle?): BrowserRoot? {
        Log.i(TAG, "onGetRoot called by $clientPackageName (uid=$clientUid, recent=${rootHints?.getBoolean(BrowserRoot.EXTRA_RECENT) == true})")
        if (clientPackageName == ANDROID_AUTO_PACKAGE ||
            clientPackageName.contains("car", ignoreCase = true) ||
            clientPackageName.contains("automotive", ignoreCase = true)
        ) {
            isAndroidAutoConnected = true
            mainHandler.post {
                pushSessionMetadata()
                syncTitleScrollSchedule()
            }
        }

        val extras = Bundle().apply {
            putBoolean(EXTRA_SEARCH_SUPPORTED, true)
            putBoolean(EXTRA_CONTENT_STYLE_SUPPORTED, true)
            putInt(
                MediaConstants.DESCRIPTION_EXTRAS_KEY_CONTENT_STYLE_BROWSABLE,
                MediaConstants.DESCRIPTION_EXTRAS_VALUE_CONTENT_STYLE_LIST_ITEM
            )
            putInt(
                MediaConstants.DESCRIPTION_EXTRAS_KEY_CONTENT_STYLE_PLAYABLE,
                MediaConstants.DESCRIPTION_EXTRAS_VALUE_CONTENT_STYLE_LIST_ITEM
            )
            putBoolean(BrowserRoot.EXTRA_OFFLINE, true)
        }

        if (rootHints?.getBoolean(BrowserRoot.EXTRA_RECENT) == true) {
            extras.putBoolean(BrowserRoot.EXTRA_RECENT, true)
            return BrowserRoot(MEDIA_ID_RECENT, extras)
        }

        return BrowserRoot(MEDIA_ID_ROOT, extras)
    }

    override fun onLoadChildren(
        parentId: String,
        result: Result<MutableList<MediaBrowserCompat.MediaItem>>
    ) {
        result.detach()
        backgroundExecutor.execute {
            try {
                try {
                    nativeAutoEnsureAppCore(applicationContext)
                } catch (_: Throwable) {}

                val items = mutableListOf<MediaBrowserCompat.MediaItem>()
                when (parentId) {
                    MEDIA_ID_RECENT -> {
                        val json = try {
                            nativeAutoGetRecent()
                        } catch (e: Throwable) {
                            Log.e(TAG, "nativeAutoGetRecent error", e)
                            "[]"
                        }
                        parseAndAddAutoItems(json, items, defaultPlayable = true)
                    }
                    MEDIA_ID_ROOT -> {
                        items.add(
                            createCategoryItem(
                                MEDIA_ID_QUEUE,
                                "Queue",
                                "Now playing and queued tracks",
                                R.drawable.ic_auto_queue,
                                childBrowsableStyle = MediaConstants.DESCRIPTION_EXTRAS_VALUE_CONTENT_STYLE_LIST_ITEM,
                                childPlayableStyle = MediaConstants.DESCRIPTION_EXTRAS_VALUE_CONTENT_STYLE_LIST_ITEM
                            )
                        )
                        items.add(
                            createCategoryItem(
                                MEDIA_ID_ALBUMS,
                                "Albums",
                                "Classical albums in library",
                                R.drawable.ic_auto_albums,
                                childBrowsableStyle = MediaConstants.DESCRIPTION_EXTRAS_VALUE_CONTENT_STYLE_GRID_ITEM,
                                childPlayableStyle = MediaConstants.DESCRIPTION_EXTRAS_VALUE_CONTENT_STYLE_LIST_ITEM
                            )
                        )
                        items.add(
                            createCategoryItem(
                                MEDIA_ID_PLAYLISTS,
                                "Playlists",
                                "Saved playlists",
                                R.drawable.ic_auto_playlists,
                                childBrowsableStyle = MediaConstants.DESCRIPTION_EXTRAS_VALUE_CONTENT_STYLE_LIST_ITEM,
                                childPlayableStyle = MediaConstants.DESCRIPTION_EXTRAS_VALUE_CONTENT_STYLE_LIST_ITEM
                            )
                        )
                        items.add(
                            createCategoryItem(
                                MEDIA_ID_COMPOSERS,
                                "Composers",
                                "Browse by classical composer",
                                R.drawable.ic_auto_composers,
                                childBrowsableStyle = MediaConstants.DESCRIPTION_EXTRAS_VALUE_CONTENT_STYLE_LIST_ITEM,
                                childPlayableStyle = MediaConstants.DESCRIPTION_EXTRAS_VALUE_CONTENT_STYLE_LIST_ITEM
                            )
                        )
                    }
                    MEDIA_ID_QUEUE -> {
                        val json = try {
                            nativeAutoGetQueue()
                        } catch (e: Throwable) {
                            Log.e(TAG, "nativeAutoGetQueue error", e)
                            "[]"
                        }
                        val queueTracks = mutableListOf<MediaBrowserCompat.MediaItem>()
                        parseAndAddAutoItems(json, queueTracks, defaultPlayable = true)
                        items.add(
                            createPlayableActionItem(
                                id = ACTION_MEDIA_RANDOM_100,
                                title = "Play 100 Random Tracks",
                                subtitle = "Replace queue with up to $RANDOM_TRACK_COUNT random tracks",
                                iconResId = R.drawable.ic_auto_shuffle
                            )
                        )
                        if (queueTracks.size >= 2) {
                            items.add(
                                createPlayableActionItem(
                                    id = "action:shuffle_queue",
                                    title = "Shuffle Queue",
                                    subtitle = "Shuffle upcoming tracks (${queueTracks.size} in queue)",
                                    iconResId = R.drawable.ic_auto_shuffle
                                )
                            )
                        }
                        items.addAll(queueTracks)
                    }
                    MEDIA_ID_ALBUMS -> {
                        val json = try {
                            nativeAutoGetAlbums()
                        } catch (e: Throwable) {
                            Log.e(TAG, "nativeAutoGetAlbums error", e)
                            "[]"
                        }
                        parseAndAddAutoItems(json, items, defaultPlayable = false)
                    }
                    MEDIA_ID_PLAYLISTS -> {
                        val json = try {
                            nativeAutoGetPlaylists()
                        } catch (e: Throwable) {
                            Log.e(TAG, "nativeAutoGetPlaylists error", e)
                            "[]"
                        }
                        parseAndAddAutoItems(json, items, defaultPlayable = false)
                    }
                    MEDIA_ID_COMPOSERS -> {
                        val json = try {
                            nativeAutoGetComposers()
                        } catch (e: Throwable) {
                            Log.e(TAG, "nativeAutoGetComposers error", e)
                            "[]"
                        }
                        parseAndAddAutoItems(json, items, defaultPlayable = false)
                    }
                    else -> {
                        if (parentId.startsWith("album:")) {
                            val albumId = parentId.removePrefix("album:")
                            val json = try {
                                nativeAutoGetAlbumTracks(albumId)
                            } catch (e: Throwable) {
                                Log.e(TAG, "nativeAutoGetAlbumTracks error", e)
                                "[]"
                            }
                            parseAndAddAutoItems(json, items, defaultPlayable = true)
                        } else if (parentId.startsWith("playlist:")) {
                            val playlistId = parentId.removePrefix("playlist:")
                            val json = try {
                                nativeAutoGetPlaylistTracks(playlistId)
                            } catch (e: Throwable) {
                                Log.e(TAG, "nativeAutoGetPlaylistTracks error", e)
                                "[]"
                            }
                            val playlistTracks = mutableListOf<MediaBrowserCompat.MediaItem>()
                            parseAndAddAutoItems(json, playlistTracks, defaultPlayable = true)
                            if (playlistTracks.size >= 2) {
                                items.add(
                                    createPlayableActionItem(
                                        id = "action:shuffle_playlist:$playlistId",
                                        title = "Shuffle Playlist",
                                        subtitle = "Play ${playlistTracks.size} tracks in shuffled order",
                                        iconResId = R.drawable.ic_auto_shuffle
                                    )
                                )
                            }
                            items.addAll(playlistTracks)
                        } else if (parentId.startsWith("composer:")) {
                            val composer = parentId.removePrefix("composer:")
                            val json = try {
                                nativeAutoGetComposerAlbums(composer)
                            } catch (e: Throwable) {
                                Log.e(TAG, "nativeAutoGetComposerAlbums error", e)
                                "[]"
                            }
                            parseAndAddAutoItems(json, items, defaultPlayable = false)
                        }
                    }
                }
                result.sendResult(items)
            } catch (e: Exception) {
                Log.e(TAG, "Error in onLoadChildren for parentId=$parentId", e)
                result.sendResult(mutableListOf())
            }
        }
    }

    override fun onSearch(
        query: String,
        extras: Bundle?,
        result: Result<MutableList<MediaBrowserCompat.MediaItem>>
    ) {
        result.detach()
        backgroundExecutor.execute {
            try {
                try {
                    nativeAutoEnsureAppCore(applicationContext)
                } catch (_: Throwable) {}
                val items = mutableListOf<MediaBrowserCompat.MediaItem>()
                val json = try {
                    nativeAutoSearch(query)
                } catch (e: Throwable) {
                    Log.e(TAG, "nativeAutoSearch error", e)
                    "[]"
                }
                parseAndAddAutoItems(json, items, defaultPlayable = true, respectJsonFlags = true)
                result.sendResult(items)
            } catch (e: Exception) {
                Log.e(TAG, "Error in onSearch for query='$query'", e)
                result.sendResult(mutableListOf())
            }
        }
    }

    private fun resourceUri(resId: Int): Uri {
        val resName = resources.getResourceEntryName(resId)
        val resType = resources.getResourceTypeName(resId)
        return Uri.parse("android.resource://$packageName/$resType/$resName")
    }

    private fun createCategoryItem(
        id: String,
        title: String,
        subtitle: String,
        iconResId: Int,
        childBrowsableStyle: Int,
        childPlayableStyle: Int
    ): MediaBrowserCompat.MediaItem {
        val extras = Bundle().apply {
            putInt(MediaConstants.DESCRIPTION_EXTRAS_KEY_CONTENT_STYLE_BROWSABLE, childBrowsableStyle)
            putInt(MediaConstants.DESCRIPTION_EXTRAS_KEY_CONTENT_STYLE_PLAYABLE, childPlayableStyle)
        }
        val desc = MediaDescriptionCompat.Builder()
            .setMediaId(id)
            .setTitle(title)
            .setSubtitle(subtitle)
            .setIconUri(resourceUri(iconResId))
            .setExtras(extras)
            .build()
        return MediaBrowserCompat.MediaItem(desc, MediaBrowserCompat.MediaItem.FLAG_BROWSABLE)
    }

    private fun createPlayableActionItem(
        id: String,
        title: String,
        subtitle: String,
        iconResId: Int
    ): MediaBrowserCompat.MediaItem {
        val desc = MediaDescriptionCompat.Builder()
            .setMediaId(id)
            .setTitle(title)
            .setSubtitle(subtitle)
            .setIconUri(resourceUri(iconResId))
            .build()
        return MediaBrowserCompat.MediaItem(desc, MediaBrowserCompat.MediaItem.FLAG_PLAYABLE)
    }

    private fun parseAndAddAutoItems(
        json: String,
        items: MutableList<MediaBrowserCompat.MediaItem>,
        defaultPlayable: Boolean,
        respectJsonFlags: Boolean = false
    ) {
        val array = JSONArray(json)
        for (i in 0 until array.length()) {
            val obj = array.getJSONObject(i)
            val id = obj.optString("id")
            val title = obj.optString("title")
            val subtitle = obj.optString("subtitle")
            val artPath = if (obj.has("artworkPath") && !obj.isNull("artworkPath")) obj.getString("artworkPath") else null
            val durationMs = obj.optLong("durationMs", 0L)

            val descBuilder = MediaDescriptionCompat.Builder()
                .setMediaId(id)
                .setTitle(title)
                .setSubtitle(subtitle)

            val contentUri = AriaArtworkProvider.getArtworkUri(this, artPath)
            if (contentUri != null) {
                descBuilder.setIconUri(contentUri)
            }

            val extras = Bundle().apply {
                if (durationMs > 0) {
                    putLong(MediaMetadataCompat.METADATA_KEY_DURATION, durationMs)
                }
                putInt(
                    MediaDescriptionCompat.EXTRA_DOWNLOAD_STATUS,
                    MediaDescriptionCompat.STATUS_DOWNLOADED.toInt()
                )
            }
            descBuilder.setExtras(extras)

            val flag = if (respectJsonFlags) {
                var f = 0
                if (obj.optBoolean("isPlayable", defaultPlayable)) {
                    f = f or MediaBrowserCompat.MediaItem.FLAG_PLAYABLE
                }
                if (obj.optBoolean("isBrowsable", !defaultPlayable)) {
                    f = f or MediaBrowserCompat.MediaItem.FLAG_BROWSABLE
                }
                if (f == 0) MediaBrowserCompat.MediaItem.FLAG_PLAYABLE else f
            } else if (defaultPlayable) {
                MediaBrowserCompat.MediaItem.FLAG_PLAYABLE
            } else {
                MediaBrowserCompat.MediaItem.FLAG_BROWSABLE
            }
            items.add(MediaBrowserCompat.MediaItem(descBuilder.build(), flag))
        }
    }

    private fun initMediaSession() {
        try {
            val session = MediaSessionCompat(this, "AriaPlaybackSession")
            session.setCallback(object : MediaSessionCompat.Callback() {
                override fun onPrepare() {
                    backgroundExecutor.execute {
                        try {
                            nativeAutoEnsureAppCore(applicationContext)
                        } catch (_: Throwable) {}
                        syncWithNowPlaying()
                    }
                }

                override fun onPrepareFromMediaId(mediaId: String?, extras: Bundle?) {
                    handlePlayFromMediaId(mediaId)
                }

                override fun onPrepareFromSearch(query: String?, extras: Bundle?) {
                    handlePlayFromSearch(query, extras)
                }

                override fun onPlay() {
                    triggerPlay()
                }

                override fun onPause() {
                    triggerPause()
                }

                override fun onSkipToNext() {
                    triggerNext()
                }

                override fun onSkipToPrevious() {
                    triggerPrevious()
                }

                override fun onSkipToQueueItem(id: Long) {
                    Log.i(TAG, "onSkipToQueueItem: $id")
                    requestAudioFocus()
                    backgroundExecutor.execute {
                        try {
                            nativeAutoEnsureAppCore(applicationContext)
                            nativeAutoPlayQueueIndex(id.toInt())
                        } catch (e: Throwable) {
                            Log.e(TAG, "onSkipToQueueItem failed for id=$id", e)
                        }
                    }
                }

                override fun onStop() {
                    triggerStop()
                }

                override fun onSeekTo(pos: Long) {
                    triggerSeekTo(pos)
                }

                override fun onPlayFromMediaId(mediaId: String?, extras: Bundle?) {
                    handlePlayFromMediaId(mediaId)
                }

                override fun onPlayFromSearch(query: String?, extras: Bundle?) {
                    handlePlayFromSearch(query, extras)
                }

                override fun onSetShuffleMode(shuffleMode: Int) {
                    val enableShuffle = shuffleMode != PlaybackStateCompat.SHUFFLE_MODE_NONE
                    triggerSetShuffle(enableShuffle)
                }

                override fun onCustomAction(action: String?, extras: Bundle?) {
                    when (action) {
                        CUSTOM_ACTION_SHUFFLE -> triggerSetShuffle(true)
                        CUSTOM_ACTION_RESTORE_ORDER -> triggerSetShuffle(false)
                    }
                }

                override fun onMediaButtonEvent(mediaButtonEvent: Intent?): Boolean {
                    return super.onMediaButtonEvent(mediaButtonEvent)
                }
            })

            val launchIntent = packageManager.getLaunchIntentForPackage(packageName) ?: Intent(this, MainActivity::class.java)
            launchIntent.flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            val sessionActivityPendingIntent = PendingIntent.getActivity(
                this,
                0,
                launchIntent,
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
            )
            session.setSessionActivity(sessionActivityPendingIntent)
            session.isActive = true
            mediaSession = session
        } catch (e: Exception) {
            Log.w(TAG, "MediaSessionCompat initialization error", e)
        }
    }

    private fun triggerSetShuffle(enableShuffle: Boolean) {
        Log.i(TAG, "triggerSetShuffle: enableShuffle=$enableShuffle")
        backgroundExecutor.execute {
            try {
                nativeAutoEnsureAppCore(applicationContext)
                if (enableShuffle) {
                    nativeAutoShuffleQueue()
                } else {
                    nativeAutoRestoreQueueOrder()
                }
                isQueueShuffled = enableShuffle
                mainHandler.post {
                    mediaSession?.setShuffleMode(
                        if (enableShuffle) {
                            PlaybackStateCompat.SHUFFLE_MODE_ALL
                        } else {
                            PlaybackStateCompat.SHUFFLE_MODE_NONE
                        }
                    )
                }
                syncWithNowPlaying()
            } catch (e: Throwable) {
                Log.e(TAG, "triggerSetShuffle failed", e)
            }
        }
    }

    private fun handlePlayFromMediaId(mediaId: String?) {
        if (mediaId.isNullOrBlank()) return
        Log.i(TAG, "handlePlayFromMediaId: $mediaId")
        requestAudioFocus()
        backgroundExecutor.execute {
            try {
                nativeAutoEnsureAppCore(applicationContext)
                if (mediaId == ACTION_MEDIA_RANDOM_100) {
                    nativeAutoPlayRandomTracks(RANDOM_TRACK_COUNT)
                    isQueueShuffled = false
                    mainHandler.post {
                        mediaSession?.setShuffleMode(PlaybackStateCompat.SHUFFLE_MODE_NONE)
                    }
                    syncWithNowPlaying()
                } else if (mediaId == "action:shuffle_queue") {
                    nativeAutoShuffleQueue()
                    isQueueShuffled = true
                    mainHandler.post {
                        mediaSession?.setShuffleMode(PlaybackStateCompat.SHUFFLE_MODE_ALL)
                    }
                    syncWithNowPlaying()
                } else if (mediaId.startsWith("action:shuffle_playlist:")) {
                    val playlistId = mediaId.removePrefix("action:shuffle_playlist:")
                    nativeAutoShufflePlaylist(playlistId)
                    isQueueShuffled = true
                    mainHandler.post {
                        mediaSession?.setShuffleMode(PlaybackStateCompat.SHUFFLE_MODE_ALL)
                    }
                    syncWithNowPlaying()
                } else if (mediaId.startsWith("queue:")) {
                    val idx = mediaId.removePrefix("queue:").toIntOrNull() ?: 0
                    nativeAutoPlayQueueIndex(idx)
                } else if (mediaId.startsWith("album:")) {
                    val albumId = mediaId.removePrefix("album:")
                    isQueueShuffled = false
                    mainHandler.post { mediaSession?.setShuffleMode(PlaybackStateCompat.SHUFFLE_MODE_NONE) }
                    nativeAutoPlayAlbum(albumId)
                } else if (mediaId.startsWith("playlist:")) {
                    val playlistId = mediaId.removePrefix("playlist:")
                    isQueueShuffled = false
                    mainHandler.post { mediaSession?.setShuffleMode(PlaybackStateCompat.SHUFFLE_MODE_NONE) }
                    nativeAutoPlayPlaylist(playlistId)
                } else if (mediaId.startsWith("track:")) {
                    if (mediaId.contains(":album:")) {
                        val parts = mediaId.split(":album:")
                        val trackId = parts[0].removePrefix("track:")
                        val albumId = parts.getOrNull(1)
                        isQueueShuffled = false
                        mainHandler.post { mediaSession?.setShuffleMode(PlaybackStateCompat.SHUFFLE_MODE_NONE) }
                        nativeAutoPlayTrack(trackId, albumId)
                    } else if (mediaId.contains(":playlist:")) {
                        val parts = mediaId.split(":playlist:")
                        val trackId = parts[0].removePrefix("track:")
                        val playlistId = parts.getOrNull(1)
                        isQueueShuffled = false
                        mainHandler.post { mediaSession?.setShuffleMode(PlaybackStateCompat.SHUFFLE_MODE_NONE) }
                        if (!playlistId.isNullOrBlank()) {
                            nativeAutoPlayPlaylistTrack(playlistId, trackId)
                        } else {
                            nativeAutoPlayTrack(trackId, null)
                        }
                    } else {
                        val trackId = mediaId.removePrefix("track:")
                        nativeAutoPlayTrack(trackId, null)
                    }
                }
            } catch (e: Throwable) {
                Log.e(TAG, "handlePlayFromMediaId failed for $mediaId", e)
            }
        }
    }

    private fun handlePlayFromSearch(query: String?, extras: Bundle? = null) {
        var resolvedQuery = query?.trim().orEmpty()
        if (resolvedQuery.isEmpty() && extras != null) {
            val title = extras.getString(MediaStore.EXTRA_MEDIA_TITLE)?.trim().orEmpty()
            val album = extras.getString(MediaStore.EXTRA_MEDIA_ALBUM)?.trim().orEmpty()
            val artist = extras.getString(MediaStore.EXTRA_MEDIA_ARTIST)?.trim().orEmpty()
            resolvedQuery = listOf(title, album, artist).firstOrNull { it.isNotEmpty() }.orEmpty()
        }
        Log.i(TAG, "handlePlayFromSearch: '$resolvedQuery'")
        requestAudioFocus()
        backgroundExecutor.execute {
            try {
                nativeAutoEnsureAppCore(applicationContext)
                nativeAutoPlayFromSearch(resolvedQuery)
            } catch (e: Throwable) {
                Log.e(TAG, "handlePlayFromSearch failed for '$resolvedQuery'", e)
            }
        }
    }

    private fun triggerPlay() {
        requestAudioFocus()
        try {
            nativeAutoPlay()
        } catch (e: Throwable) {
            Log.e(TAG, "nativeAutoPlay call failed", e)
        }
    }

    private fun triggerPause() {
        try {
            nativeAutoPause()
        } catch (e: Throwable) {
            Log.e(TAG, "nativeAutoPause call failed", e)
        }
    }

    private fun triggerPlayPause() {
        try {
            nativeAutoPlayPause()
        } catch (e: Throwable) {
            Log.e(TAG, "nativeAutoPlayPause call failed", e)
        }
    }

    private fun triggerNext() {
        try {
            nativeAutoNext()
        } catch (e: Throwable) {
            Log.e(TAG, "nativeAutoNext call failed", e)
        }
    }

    private fun triggerPrevious() {
        try {
            nativeAutoPrevious()
        } catch (e: Throwable) {
            Log.e(TAG, "nativeAutoPrevious call failed", e)
        }
    }

    private fun triggerStop() {
        try {
            nativeAutoStop()
        } catch (e: Throwable) {
            Log.e(TAG, "nativeAutoStop call failed", e)
        }
    }

    private fun triggerSeekTo(pos: Long) {
        try {
            nativeAutoSeekTo(pos)
        } catch (e: Throwable) {
            Log.e(TAG, "nativeAutoSeekTo call failed", e)
        }
    }

    private fun syncWithNowPlaying() {
        val seq = nowPlayingSyncSeq.incrementAndGet()
        nowPlayingExecutor.execute {
            if (seq != nowPlayingSyncSeq.get()) return@execute
            try {
                val jsonStr = nativeAutoGetNowPlaying()
                if (seq != nowPlayingSyncSeq.get()) return@execute
                if (!jsonStr.isNullOrBlank()) {
                    val obj = JSONObject(jsonStr)
                    val title = obj.optString("title", currentTitle)
                    val artist = if (obj.has("artist") && !obj.isNull("artist")) obj.optString("artist", "") else null
                    val workTitle = if (obj.has("workTitle") && !obj.isNull("workTitle")) obj.optString("workTitle", "") else null
                    val movementTitle = if (obj.has("movementTitle") && !obj.isNull("movementTitle")) obj.optString("movementTitle", "") else null
                    val row3Credits = if (obj.has("row3Credits") && !obj.isNull("row3Credits")) obj.optString("row3Credits", "") else null
                    val album = if (obj.has("album") && !obj.isNull("album")) obj.optString("album", "") else null
                    val spec = if (obj.has("spec") && !obj.isNull("spec")) obj.optString("spec", "") else null
                    val pos = obj.optLong("positionMs", currentPositionMs)
                    val dur = obj.optLong("durationMs", currentDurationMs)
                    val playing = obj.optBoolean("isPlaying", isPlaying)
                    val scrollEnabled = obj.optBoolean("titleScrollEnabled", isTitleScrollEnabled)
                    val activeQueueIdx = if (obj.has("activeQueueIndex") && !obj.isNull("activeQueueIndex")) {
                        obj.optInt("activeQueueIndex", -1)
                    } else {
                        -1
                    }
                    val artPath = if (obj.has("artworkPath") && !obj.isNull("artworkPath")) obj.getString("artworkPath") else null

                    // Phase 1: push formatted Now Playing metadata immediately (before bitmap decode & full queue build)
                    // so Android Auto never flashes raw unformatted titles or waits on queue serialization.
                    mainHandler.post {
                        if (seq != nowPlayingSyncSeq.get()) return@post
                        val expectedTitle = pendingFormattedTitle
                        if (expectedTitle != null && title != expectedTitle) {
                            // Rust's PlaybackSnapshot had not refreshed to the new track yet; retry shortly
                            // without pushing stale or raw metadata.
                            if (pendingSyncRetries < 8) {
                                pendingSyncRetries += 1
                                mainHandler.removeCallbacks(pendingSyncRetryRunnable)
                                mainHandler.postDelayed(pendingSyncRetryRunnable, 25L)
                                return@post
                            }
                        }
                        clearPendingFormattedSync()

                        val artPathChanged = artPath != currentArtworkPath
                        if (!title.isNullOrBlank() && title != "Aria") currentTitle = title
                        if (artist != null && artist != "Playing audio") currentArtist = artist
                        if (workTitle != null) currentWorkTitle = workTitle
                        if (movementTitle != null) currentMovementTitle = movementTitle
                        if (row3Credits != null) currentRow3Credits = row3Credits
                        if (album != null) currentAlbum = album
                        if (spec != null) currentAudioSpec = spec
                        currentPositionMs = pos
                        currentDurationMs = dur
                        currentActiveQueueIndex = activeQueueIdx
                        isPlaying = playing
                        isTitleScrollEnabled = scrollEnabled
                        if (artPathChanged) {
                            currentArtworkPath = artPath
                            currentCachedArtBitmap = null
                        }
                        updateSessionAndNotification()

                        // Phase 2: decode bitmap for notification/fallback and rebuild full MediaSession queue
                        // on the separate backgroundExecutor so it never blocks subsequent Phase 1 metadata syncs.
                        backgroundExecutor.execute(Runnable phase2@{
                            if (seq != nowPlayingSyncSeq.get()) return@phase2
                            val decodedBitmap = if (artPathChanged) {
                                loadArtworkBitmap(artPath)
                            } else {
                                null
                            }
                            val queueItems = buildSessionQueueItems()
                            if (seq != nowPlayingSyncSeq.get()) return@phase2

                            mainHandler.post(Runnable phase2Post@{
                                if (seq != nowPlayingSyncSeq.get()) return@phase2Post
                                var bitmapUpdated = false
                                if (artPathChanged && artPath == currentArtworkPath && decodedBitmap != null) {
                                    currentCachedArtBitmap = decodedBitmap
                                    bitmapUpdated = true
                                }
                                mediaSession?.let { session ->
                                    session.setQueueTitle("Current Queue")
                                    session.setQueue(queueItems)
                                }
                                if (bitmapUpdated) {
                                    updateSessionAndNotification()
                                }
                            })
                        })
                    }
                }
            } catch (e: Throwable) {
                Log.w(TAG, "syncWithNowPlaying error", e)
            }
        }
    }

    private fun buildSessionQueueItems(): List<MediaSessionCompat.QueueItem> {
        return try {
            val json = nativeAutoGetQueue()
            val array = JSONArray(json)
            val result = ArrayList<MediaSessionCompat.QueueItem>(array.length())
            for (i in 0 until array.length()) {
                val obj = array.getJSONObject(i)
                val id = obj.optString("id", "queue:$i")
                val title = obj.optString("title")
                val subtitle = obj.optString("subtitle")
                val artPath = if (obj.has("artworkPath") && !obj.isNull("artworkPath")) obj.getString("artworkPath") else null

                val descBuilder = MediaDescriptionCompat.Builder()
                    .setMediaId(id)
                    .setTitle(title)
                    .setSubtitle(subtitle)
                AriaArtworkProvider.getArtworkUri(this, artPath)?.let { descBuilder.setIconUri(it) }
                result.add(MediaSessionCompat.QueueItem(descBuilder.build(), i.toLong()))
            }
            result
        } catch (e: Throwable) {
            Log.w(TAG, "buildSessionQueueItems error", e)
            emptyList()
        }
    }

    private fun registerNoisyReceiver() {
        if (!noisyReceiverRegistered) {
            val filter = IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                registerReceiver(noisyReceiver, filter, Context.RECEIVER_NOT_EXPORTED)
            } else {
                registerReceiver(noisyReceiver, filter)
            }
            noisyReceiverRegistered = true
        }
    }

    private fun unregisterNoisyReceiver() {
        if (noisyReceiverRegistered) {
            try {
                unregisterReceiver(noisyReceiver)
            } catch (_: Exception) {}
            noisyReceiverRegistered = false
        }
    }

    private fun registerAudioDeviceCallback() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M) {
            val audioManager = getSystemService(Context.AUDIO_SERVICE) as? AudioManager ?: return
            val callback = object : AudioDeviceCallback() {
                override fun onAudioDevicesRemoved(removedDevices: Array<out AudioDeviceInfo>?) {
                    checkAndStopIfOnlySpeakerRemaining()
                }
            }
            audioManager.registerAudioDeviceCallback(callback, null)
            this.audioDeviceCallback = callback
        }
    }

    private fun unregisterAudioDeviceCallback() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.M && audioDeviceCallback != null) {
            val audioManager = getSystemService(Context.AUDIO_SERVICE) as? AudioManager
            audioManager?.unregisterAudioDeviceCallback(audioDeviceCallback)
            audioDeviceCallback = null
        }
    }

    fun checkAndStopIfOnlySpeakerRemaining() {
        if (isPlaying && !hasExternalAudioOutput(this)) {
            Log.i(TAG, "External audio device disconnected and only speaker remains -> stopping playback")
            handleAudioBecomingNoisy()
        }
    }

    fun handleAudioBecomingNoisy() {
        Log.i(TAG, "Silencing and stopping playback due to audio output disconnect")
        isPlaying = false
        try {
            AriaBitPerfectPlayer.silenceActivePlayback()
        } catch (e: Throwable) {
            Log.w(TAG, "silenceActivePlayback failed", e)
        }
        try {
            nativeAutoStop()
        } catch (e: Throwable) {
            Log.e(TAG, "nativeAutoStop failed", e)
        }
        updateSessionAndNotification()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        MediaButtonReceiver.handleIntent(mediaSession, intent)

        val action = intent?.action ?: ACTION_START
        if (!hasEnteredForeground) {
            try {
                val notification = buildNotification()
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    startForeground(
                        NOTIFICATION_ID,
                        notification,
                        ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
                    )
                } else {
                    startForeground(NOTIFICATION_ID, notification)
                }
                hasEnteredForeground = true
            } catch (e: Exception) {
                Log.w(TAG, "Initial startForeground failed", e)
            }
        }
        when (action) {
            ACTION_PLAY_PAUSE -> {
                triggerPlayPause()
                return START_NOT_STICKY
            }
            ACTION_PREVIOUS -> {
                triggerPrevious()
                return START_NOT_STICKY
            }
            ACTION_NEXT -> {
                triggerNext()
                return START_NOT_STICKY
            }
            ACTION_VOLUME_DOWN -> {
                val audioManager = getSystemService(Context.AUDIO_SERVICE) as? AudioManager
                audioManager?.adjustStreamVolume(
                    AudioManager.STREAM_MUSIC,
                    AudioManager.ADJUST_LOWER,
                    AudioManager.FLAG_SHOW_UI
                )
                return START_NOT_STICKY
            }
            ACTION_VOLUME_UP -> {
                val audioManager = getSystemService(Context.AUDIO_SERVICE) as? AudioManager
                audioManager?.adjustStreamVolume(
                    AudioManager.STREAM_MUSIC,
                    AudioManager.ADJUST_RAISE,
                    AudioManager.FLAG_SHOW_UI
                )
                return START_NOT_STICKY
            }
            ACTION_STOP -> {
                Log.i(TAG, "Stopping playback service")
                isPlaying = false
                hasEnteredForeground = false
                clearPendingFormattedSync()
                stopTitleScroll(resetOffset = true)
                abandonAudioFocus()
                releaseLocks()
                mediaSession?.let { session ->
                    val stoppedState = PlaybackStateCompat.Builder()
                        .setActions(
                            PlaybackStateCompat.ACTION_PLAY or
                                PlaybackStateCompat.ACTION_PLAY_PAUSE or
                                PlaybackStateCompat.ACTION_PLAY_FROM_MEDIA_ID or
                                PlaybackStateCompat.ACTION_PLAY_FROM_SEARCH or
                                PlaybackStateCompat.ACTION_PREPARE or
                                PlaybackStateCompat.ACTION_PREPARE_FROM_MEDIA_ID or
                                PlaybackStateCompat.ACTION_PREPARE_FROM_SEARCH or
                                PlaybackStateCompat.ACTION_SKIP_TO_QUEUE_ITEM
                        )
                        .setState(PlaybackStateCompat.STATE_STOPPED, 0L, 0.0f, SystemClock.elapsedRealtime())
                        .build()
                    session.setPlaybackState(stoppedState)
                    session.isActive = false
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                    stopForeground(STOP_FOREGROUND_REMOVE)
                } else {
                    @Suppress("DEPRECATION")
                    stopForeground(true)
                }
                stopSelf()
                return START_NOT_STICKY
            }
            ACTION_START, ACTION_UPDATE -> {
                val newTitle = intent?.getStringExtra(EXTRA_TITLE)
                val newArtist = intent?.getStringExtra(EXTRA_ARTIST)
                val newAudioSpec = intent?.getStringExtra(EXTRA_AUDIO_SPEC)
                val newIsPlaying = intent?.getBooleanExtra(EXTRA_IS_PLAYING, true) ?: true

                val titleChanged = !newTitle.isNullOrBlank() && newTitle != "Aria" && newTitle != currentTitle
                val carMode = AriaBitPerfectPlayer.isCarModeActive(this)

                if (!newTitle.isNullOrBlank() && newTitle != "Aria") {
                    if (titleChanged) {
                        currentWorkTitle = ""
                        currentMovementTitle = ""
                        currentRow3Credits = ""
                        stopTitleScroll(resetOffset = true)
                        if (carMode) {
                            pendingFormattedTitle = newTitle
                            pendingSyncRetries = 0
                            mainHandler.removeCallbacks(pendingMetadataFallbackRunnable)
                            mainHandler.removeCallbacks(pendingSyncRetryRunnable)
                            mainHandler.postDelayed(pendingMetadataFallbackRunnable, 800L)
                        } else {
                            clearPendingFormattedSync()
                        }
                    }
                    currentTitle = newTitle
                }
                if (!newArtist.isNullOrBlank() && newArtist != "Playing audio") {
                    currentArtist = newArtist
                }
                if (!newAudioSpec.isNullOrBlank()) {
                    currentAudioSpec = newAudioSpec
                }
                isPlaying = newIsPlaying

                if (isPlaying) {
                    requestAudioFocus()
                    acquireLocks()
                } else {
                    releaseWakeLock()
                }

                syncWithNowPlaying()
                updateSessionAndNotification(deferMetadataUpdate = carMode && pendingFormattedTitle != null)
            }
        }
        return START_NOT_STICKY
    }

    private fun pushSessionMetadata() {
        val session = mediaSession ?: return
        val carMode = AriaBitPerfectPlayer.isCarModeActive(this)
        if (carMode && pendingFormattedTitle != null) {
            return
        }
        val rows = AutoTitleFormatter.resolveRow1AndRow2(
            currentWorkTitle,
            currentMovementTitle,
            currentTitle,
            carMode
        )
        val displayTitle = AutoTitleFormatter.formatTitleAtOffset(
            rows.row1,
            titleScrollOffset,
            carMode,
            isTitleScrollEnabled
        )
        val displaySubtitle = AutoTitleFormatter.formatSubtitle(
            rows.row2,
            currentRow3Credits,
            currentArtist,
            carMode
        )
        if (titleScrollOffset == 0) {
            Log.i(
                TAG,
                "pushSessionMetadata(carMode=$carMode): row1='$displayTitle' sub='${displaySubtitle.replace("\n", " | ")}'"
            )
        }
        val metaBuilder = MediaMetadataCompat.Builder()
            .putString(MediaMetadataCompat.METADATA_KEY_TITLE, displayTitle)
            .putString(MediaMetadataCompat.METADATA_KEY_DISPLAY_TITLE, displayTitle)
            .putString(MediaMetadataCompat.METADATA_KEY_ARTIST, displaySubtitle)
            .putString(MediaMetadataCompat.METADATA_KEY_DISPLAY_SUBTITLE, displaySubtitle)
            .putString(MediaMetadataCompat.METADATA_KEY_ALBUM_ARTIST, currentArtist)

        if (currentAlbum.isNotBlank()) {
            metaBuilder.putString(MediaMetadataCompat.METADATA_KEY_ALBUM, currentAlbum)
        }

        if (currentDurationMs > 0) {
            metaBuilder.putLong(MediaMetadataCompat.METADATA_KEY_DURATION, currentDurationMs)
        }

        val artUri = AriaArtworkProvider.getArtworkUri(this, currentArtworkPath)?.toString()
        if (!artUri.isNullOrBlank()) {
            metaBuilder.putString(MediaMetadataCompat.METADATA_KEY_ALBUM_ART_URI, artUri)
            metaBuilder.putString(MediaMetadataCompat.METADATA_KEY_DISPLAY_ICON_URI, artUri)
        }

        val art = currentCachedArtBitmap
        if (art != null) {
            metaBuilder.putBitmap(MediaMetadataCompat.METADATA_KEY_ALBUM_ART, art)
            metaBuilder.putBitmap(MediaMetadataCompat.METADATA_KEY_DISPLAY_ICON, art)
        }

        session.setMetadata(metaBuilder.build())
    }

    private fun updateSessionAndNotification(deferMetadataUpdate: Boolean = false) {
        val carMode = AriaBitPerfectPlayer.isCarModeActive(this)
        val shouldDefer = deferMetadataUpdate || (carMode && pendingFormattedTitle != null)
        val session = mediaSession
        if (session != null) {
            if (isPlaying && !session.isActive) {
                session.isActive = true
            }
            if (shouldDefer) {
                stopTitleScroll(resetOffset = true)
            } else {
                val state = if (isPlaying) {
                    PlaybackStateCompat.STATE_PLAYING
                } else {
                    PlaybackStateCompat.STATE_PAUSED
                }
                val playbackSpeed = if (isPlaying) 1.0f else 0.0f
                val stateBuilder = PlaybackStateCompat.Builder()
                    .setActions(
                        PlaybackStateCompat.ACTION_PLAY or
                            PlaybackStateCompat.ACTION_PAUSE or
                            PlaybackStateCompat.ACTION_PLAY_PAUSE or
                            PlaybackStateCompat.ACTION_SKIP_TO_NEXT or
                            PlaybackStateCompat.ACTION_SKIP_TO_PREVIOUS or
                            PlaybackStateCompat.ACTION_SKIP_TO_QUEUE_ITEM or
                            PlaybackStateCompat.ACTION_SET_SHUFFLE_MODE or
                            PlaybackStateCompat.ACTION_SEEK_TO or
                            PlaybackStateCompat.ACTION_STOP or
                            PlaybackStateCompat.ACTION_PLAY_FROM_MEDIA_ID or
                            PlaybackStateCompat.ACTION_PLAY_FROM_SEARCH or
                            PlaybackStateCompat.ACTION_PREPARE or
                            PlaybackStateCompat.ACTION_PREPARE_FROM_MEDIA_ID or
                            PlaybackStateCompat.ACTION_PREPARE_FROM_SEARCH
                    )
                    .addCustomAction(
                        if (isQueueShuffled) {
                            PlaybackStateCompat.CustomAction.Builder(
                                CUSTOM_ACTION_RESTORE_ORDER,
                                "Restore Order",
                                R.drawable.ic_auto_shuffle_on
                            ).build()
                        } else {
                            PlaybackStateCompat.CustomAction.Builder(
                                CUSTOM_ACTION_SHUFFLE,
                                "Shuffle Queue",
                                R.drawable.ic_auto_shuffle
                            ).build()
                        }
                    )
                    .setState(
                        state,
                        currentPositionMs,
                        playbackSpeed,
                        SystemClock.elapsedRealtime()
                    )
                if (currentActiveQueueIndex >= 0) {
                    stateBuilder.setActiveQueueItemId(currentActiveQueueIndex.toLong())
                }
                session.setPlaybackState(stateBuilder.build())

                if (activeRow1Title(carMode) != titleScrollTargetTitle) {
                    titleScrollOffset = 0
                }
                pushSessionMetadata()
                syncTitleScrollSchedule()
            }
        }

        if (!shouldDefer) {
            try {
                notifyChildrenChanged(MEDIA_ID_QUEUE)
            } catch (_: Exception) {}
        }

        val notification = buildNotification()
        val notificationManager = getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
        try {
            if (isPlaying || !hasEnteredForeground) {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    startForeground(
                        NOTIFICATION_ID,
                        notification,
                        ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
                    )
                } else {
                    startForeground(NOTIFICATION_ID, notification)
                }
                hasEnteredForeground = true
            }
            if (!isPlaying) {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
                    stopForeground(STOP_FOREGROUND_DETACH)
                } else {
                    @Suppress("DEPRECATION")
                    stopForeground(false)
                }
                notificationManager?.notify(NOTIFICATION_ID, notification)
            }
        } catch (e: Exception) {
            Log.e(TAG, "Notification / Foreground state error", e)
        }
    }

    private fun createNotificationChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            val manager = getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
            try {
                manager?.deleteNotificationChannel("aria_playback_channel")
                manager?.deleteNotificationChannel("aria_playback_channel_v2")
                manager?.deleteNotificationChannel("aria_playback_channel_v3")
            } catch (_: Exception) {}

            val channel = NotificationChannel(
                CHANNEL_ID,
                "Aria Audio Playback",
                NotificationManager.IMPORTANCE_DEFAULT
            ).apply {
                description = "Shows currently playing track and controls background playback"
                setSound(null, null)
                enableVibration(false)
                setShowBadge(true)
                lockscreenVisibility = Notification.VISIBILITY_PUBLIC
            }
            manager?.createNotificationChannel(channel)
        }
    }

    private fun buildNotification(): Notification {
        val launchIntent = packageManager.getLaunchIntentForPackage(packageName) ?: Intent(this, MainActivity::class.java)
        launchIntent.flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
        val contentPendingIntent = PendingIntent.getActivity(
            this,
            0,
            launchIntent,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )

        fun createServicePendingIntent(action: String, requestCode: Int): PendingIntent {
            val intent = Intent(this, AriaPlaybackService::class.java).apply {
                this.action = action
            }
            return PendingIntent.getService(
                this,
                requestCode,
                intent,
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
            )
        }

        val prevPendingIntent = createServicePendingIntent(ACTION_PREVIOUS, 1)
        val playPausePendingIntent = createServicePendingIntent(ACTION_PLAY_PAUSE, 2)
        val nextPendingIntent = createServicePendingIntent(ACTION_NEXT, 3)
        val volDownPendingIntent = createServicePendingIntent(ACTION_VOLUME_DOWN, 4)
        val volUpPendingIntent = createServicePendingIntent(ACTION_VOLUME_UP, 5)

        val playPauseIcon = if (isPlaying) {
            android.R.drawable.ic_media_pause
        } else {
            android.R.drawable.ic_media_play
        }
        val playPauseTitle = if (isPlaying) "Pause" else "Play"

        val builder = NotificationCompat.Builder(this, CHANNEL_ID)
            .setContentTitle(currentTitle)
            .setContentText(currentArtist)
            .setSmallIcon(R.drawable.ic_player_notification)
            .setOngoing(isPlaying)
            .setOnlyAlertOnce(true)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .setContentIntent(contentPendingIntent)
            .setCategory(NotificationCompat.CATEGORY_TRANSPORT)
            .addAction(
                NotificationCompat.Action.Builder(
                    android.R.drawable.ic_media_previous,
                    "Previous",
                    prevPendingIntent
                ).build()
            )
            .addAction(
                NotificationCompat.Action.Builder(
                    playPauseIcon,
                    playPauseTitle,
                    playPausePendingIntent
                ).build()
            )
            .addAction(
                NotificationCompat.Action.Builder(
                    android.R.drawable.ic_media_next,
                    "Next",
                    nextPendingIntent
                ).build()
            )
            .addAction(
                NotificationCompat.Action.Builder(
                    R.drawable.ic_vol_down,
                    "Vol -",
                    volDownPendingIntent
                ).build()
            )
            .addAction(
                NotificationCompat.Action.Builder(
                    R.drawable.ic_vol_up,
                    "Vol +",
                    volUpPendingIntent
                ).build()
            )

        if (currentAudioSpec.isNotBlank()) {
            builder.setSubText(currentAudioSpec)
        }

        val art = currentCachedArtBitmap
        if (art != null) {
            builder.setLargeIcon(art)
        }

        mediaSession?.let { session ->
            val mediaStyle = MediaNotificationCompat.MediaStyle()
                .setMediaSession(session.sessionToken)
                .setShowActionsInCompactView(0, 1, 2)
            builder.setStyle(mediaStyle)
        }

        return builder.build()
    }

    private fun acquireLocks() {
        try {
            if (wakeLock == null) {
                val pm = getSystemService(Context.POWER_SERVICE) as? PowerManager
                wakeLock = pm?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "Aria:PlaybackWakeLock")?.apply {
                    setReferenceCounted(false)
                }
            }
            wakeLock?.let {
                if (!it.isHeld) {
                    it.acquire(24 * 60 * 60 * 1000L) // 24 hour safety ceiling
                }
            }
        } catch (e: Exception) {
            Log.w(TAG, "Could not acquire WakeLock", e)
        }

        try {
            if (wifiLock == null) {
                val wm = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
                val wifiMode = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    WifiManager.WIFI_MODE_FULL_LOW_LATENCY
                } else {
                    @Suppress("DEPRECATION")
                    WifiManager.WIFI_MODE_FULL_HIGH_PERF
                }
                wifiLock = wm?.createWifiLock(wifiMode, "Aria:PlaybackWifiLock")?.apply {
                    setReferenceCounted(false)
                }
            }
            wifiLock?.let {
                if (!it.isHeld) {
                    it.acquire()
                    logDiagnostic(2, "Playback", "Acquired WifiLock (mode=${if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) "LOW_LATENCY" else "HIGH_PERF"})")
                }
            }
        } catch (e: Exception) {
            Log.w(TAG, "Could not acquire WifiLock", e)
        }
    }

    private fun releaseWakeLock() {
        try {
            wakeLock?.let {
                if (it.isHeld) it.release()
            }
            wakeLock = null
        } catch (e: Exception) {
            Log.w(TAG, "Error releasing WakeLock", e)
        }
    }

    private fun releaseLocks() {
        releaseWakeLock()
        try {
            wifiLock?.let {
                if (it.isHeld) it.release()
            }
            wifiLock = null
        } catch (e: Exception) {
            Log.w(TAG, "Error releasing WifiLock", e)
        }
    }

    override fun onDestroy() {
        if (instance === this) {
            instance = null
        }
        isServiceRunning = false
        isAndroidAutoConnected = false
        clearPendingFormattedSync()
        stopTitleScroll(resetOffset = true)
        abandonAudioFocus()
        unregisterNoisyReceiver()
        unregisterAudioDeviceCallback()
        mediaSession?.isActive = false
        mediaSession?.release()
        mediaSession = null
        releaseLocks()
        Log.i(TAG, "AriaPlaybackService destroyed")
        super.onDestroy()
    }
}
