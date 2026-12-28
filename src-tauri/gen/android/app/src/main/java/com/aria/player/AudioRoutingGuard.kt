package com.aria.player

import android.media.AudioDeviceInfo

/**
 * Tracks whether an AudioTrack has been routed to an external output device so that
 * unexpected fallbacks from headphones/earbuds/USB DAC to the built-in speaker stop
 * playback ("becoming noisy"), while intentional playback started or resumed on the
 * built-in speaker is allowed to play normally.
 */
internal class AudioRoutingGuard(
    initialTargetDeviceType: Int? = null,
    initialCarMode: Boolean = false
) {
    @Volatile
    private var hadExternalRoute: Boolean =
        !initialCarMode &&
            initialTargetDeviceType != null &&
            isExternalAudioOutputType(initialTargetDeviceType)

    fun hasHadExternalRoute(): Boolean = hadExternalRoute

    /**
     * Called when playback is explicitly started or resumed. If no external output is
     * connected at that moment, playback is intentionally targeting the built-in speaker.
     */
    fun onPlaybackStarted(hasExternalOutputConnected: Boolean, isCarMode: Boolean) {
        if (!isCarMode && !hasExternalOutputConnected) {
            hadExternalRoute = false
        }
    }

    /**
     * Updates routing history for [routedDeviceType] and returns true iff playback should
     * stop immediately because audio unexpectedly fell back from an external output to
     * the built-in speaker/earpiece.
     */
    fun onRouteChanged(
        routedDeviceType: Int,
        isCarMode: Boolean,
        hasExternalOutputConnected: Boolean,
        isActivelyPlaying: Boolean
    ): Boolean {
        if (isExternalAudioOutputType(routedDeviceType)) {
            hadExternalRoute = true
            return false
        }

        if (!isBuiltInSpeakerType(routedDeviceType)) {
            return false
        }

        return hadExternalRoute &&
            isActivelyPlaying &&
            !isCarMode &&
            !hasExternalOutputConnected
    }

    companion object {
        fun isBuiltInSpeakerType(deviceType: Int): Boolean {
            return deviceType == AudioDeviceInfo.TYPE_BUILTIN_SPEAKER ||
                deviceType == AudioDeviceInfo.TYPE_BUILTIN_EARPIECE
        }

        fun isExternalAudioOutputType(deviceType: Int): Boolean {
            return when (deviceType) {
                AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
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

        fun shouldStopAfterDevicesRemoved(
            removedSinkDeviceTypes: Collection<Int>,
            isPlaying: Boolean,
            isCarMode: Boolean,
            hasExternalOutputConnected: Boolean
        ): Boolean {
            if (!isPlaying || isCarMode || hasExternalOutputConnected) {
                return false
            }
            return removedSinkDeviceTypes.any { isExternalAudioOutputType(it) }
        }
    }
}
