package com.aria.player

import android.media.AudioDeviceInfo
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AudioRoutingGuardTest {
    @Test
    fun allowsInitialPlaybackOnBuiltInSpeakerWhenNoEarbudsConnected() {
        val guard = AudioRoutingGuard(
            initialTargetDeviceType = AudioDeviceInfo.TYPE_BUILTIN_SPEAKER,
            initialCarMode = false
        )

        guard.onPlaybackStarted(hasExternalOutputConnected = false, isCarMode = false)

        val shouldStop = guard.onRouteChanged(
            routedDeviceType = AudioDeviceInfo.TYPE_BUILTIN_SPEAKER,
            isCarMode = false,
            hasExternalOutputConnected = false,
            isActivelyPlaying = true
        )
        assertFalse(shouldStop)
        assertFalse(guard.hasHadExternalRoute())
    }

    @Test
    fun stopsWhenBluetoothEarbudsDisconnectAndRerouteToSpeaker() {
        val guard = AudioRoutingGuard(
            initialTargetDeviceType = AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
            initialCarMode = false
        )
        guard.onPlaybackStarted(hasExternalOutputConnected = true, isCarMode = false)

        assertFalse(
            guard.onRouteChanged(
                routedDeviceType = AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
                isCarMode = false,
                hasExternalOutputConnected = true,
                isActivelyPlaying = true
            )
        )
        assertTrue(guard.hasHadExternalRoute())

        assertTrue(
            guard.onRouteChanged(
                routedDeviceType = AudioDeviceInfo.TYPE_BUILTIN_SPEAKER,
                isCarMode = false,
                hasExternalOutputConnected = false,
                isActivelyPlaying = true
            )
        )
    }

    @Test
    fun stopsWhenUsbDacDisconnectsBeforeFirstRoutingCallback() {
        val guard = AudioRoutingGuard(
            initialTargetDeviceType = AudioDeviceInfo.TYPE_USB_DEVICE,
            initialCarMode = false
        )

        assertTrue(
            guard.onRouteChanged(
                routedDeviceType = AudioDeviceInfo.TYPE_BUILTIN_SPEAKER,
                isCarMode = false,
                hasExternalOutputConnected = false,
                isActivelyPlaying = true
            )
        )
    }

    @Test
    fun stopsWhenEarbudsConnectedMidPlaybackAreLaterDisconnected() {
        val guard = AudioRoutingGuard(
            initialTargetDeviceType = AudioDeviceInfo.TYPE_BUILTIN_SPEAKER,
            initialCarMode = false
        )

        // Start on speaker -> allowed
        assertFalse(
            guard.onRouteChanged(
                routedDeviceType = AudioDeviceInfo.TYPE_BUILTIN_SPEAKER,
                isCarMode = false,
                hasExternalOutputConnected = false,
                isActivelyPlaying = true
            )
        )

        // Earbuds connect -> now routed externally
        assertFalse(
            guard.onRouteChanged(
                routedDeviceType = AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
                isCarMode = false,
                hasExternalOutputConnected = true,
                isActivelyPlaying = true
            )
        )
        assertTrue(guard.hasHadExternalRoute())

        // Earbuds disconnect -> falls back to speaker -> stop
        assertTrue(
            guard.onRouteChanged(
                routedDeviceType = AudioDeviceInfo.TYPE_BUILTIN_SPEAKER,
                isCarMode = false,
                hasExternalOutputConnected = false,
                isActivelyPlaying = true
            )
        )
    }

    @Test
    fun allowsExplicitResumeOnSpeakerAfterDisconnectingEarbudsWhilePaused() {
        val guard = AudioRoutingGuard(
            initialTargetDeviceType = AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
            initialCarMode = false
        )

        // Routing fallback while paused should not stop
        assertFalse(
            guard.onRouteChanged(
                routedDeviceType = AudioDeviceInfo.TYPE_BUILTIN_SPEAKER,
                isCarMode = false,
                hasExternalOutputConnected = false,
                isActivelyPlaying = false
            )
        )

        // User explicitly presses Play with no external devices connected
        guard.onPlaybackStarted(hasExternalOutputConnected = false, isCarMode = false)
        assertFalse(guard.hasHadExternalRoute())

        assertFalse(
            guard.onRouteChanged(
                routedDeviceType = AudioDeviceInfo.TYPE_BUILTIN_SPEAKER,
                isCarMode = false,
                hasExternalOutputConnected = false,
                isActivelyPlaying = true
            )
        )
    }

    @Test
    fun deviceRemovalOnlyStopsWhenExternalOutputSinkWasRemoved() {
        // Removing non-external or SCO devices while playing on speaker must not stop playback
        assertFalse(
            AudioRoutingGuard.shouldStopAfterDevicesRemoved(
                removedSinkDeviceTypes = emptyList(),
                isPlaying = true,
                isCarMode = false,
                hasExternalOutputConnected = false
            )
        )
        assertFalse(
            AudioRoutingGuard.shouldStopAfterDevicesRemoved(
                removedSinkDeviceTypes = listOf(AudioDeviceInfo.TYPE_BLUETOOTH_SCO),
                isPlaying = true,
                isCarMode = false,
                hasExternalOutputConnected = false
            )
        )

        // Removing earbuds when no other external output remains must stop playback
        assertTrue(
            AudioRoutingGuard.shouldStopAfterDevicesRemoved(
                removedSinkDeviceTypes = listOf(AudioDeviceInfo.TYPE_BLUETOOTH_A2DP),
                isPlaying = true,
                isCarMode = false,
                hasExternalOutputConnected = false
            )
        )

        // Still another external output connected -> keep playing
        assertFalse(
            AudioRoutingGuard.shouldStopAfterDevicesRemoved(
                removedSinkDeviceTypes = listOf(AudioDeviceInfo.TYPE_BLUETOOTH_A2DP),
                isPlaying = true,
                isCarMode = false,
                hasExternalOutputConnected = true
            )
        )

        // Car mode -> never stop
        assertFalse(
            AudioRoutingGuard.shouldStopAfterDevicesRemoved(
                removedSinkDeviceTypes = listOf(AudioDeviceInfo.TYPE_USB_DEVICE),
                isPlaying = true,
                isCarMode = true,
                hasExternalOutputConnected = false
            )
        )
    }
}
