package com.aria.player

import android.support.v4.media.session.PlaybackStateCompat
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class AutoShuffleActionsTest {
    @Test
    fun nowPlayingShuffleActionAlwaysTargetsShuffleRemaining() {
        val spec = AutoShuffleActions.nowPlayingShuffleAction()
        assertEquals(AutoShuffleActions.CUSTOM_ACTION_SHUFFLE_REMAINING, spec.action)
        assertEquals("Shuffle Remaining", spec.label)

        // Repeated taps on the Now Playing shuffle icon always shuffle remaining tracks
        repeat(3) {
            assertEquals(
                AutoShuffleActions.QueueOrderCommand.SHUFFLE_REMAINING,
                AutoShuffleActions.resolveCustomAction(spec.action)
            )
        }
    }

    @Test
    fun resolveCustomActionHandlesKnownAndUnknownActions() {
        assertEquals(
            AutoShuffleActions.QueueOrderCommand.SHUFFLE_REMAINING,
            AutoShuffleActions.resolveCustomAction(AutoShuffleActions.CUSTOM_ACTION_SHUFFLE_REMAINING)
        )
        assertEquals(
            AutoShuffleActions.QueueOrderCommand.RESTORE_ORDER,
            AutoShuffleActions.resolveCustomAction(AutoShuffleActions.CUSTOM_ACTION_RESTORE_ORDER)
        )
        assertNull(AutoShuffleActions.resolveCustomAction(null))
        assertNull(AutoShuffleActions.resolveCustomAction("com.aria.player.custom.UNKNOWN"))
    }

    @Test
    fun resolveShuffleModeMapsShuffleAndRestoreCommands() {
        assertEquals(
            AutoShuffleActions.QueueOrderCommand.SHUFFLE_REMAINING,
            AutoShuffleActions.resolveShuffleMode(PlaybackStateCompat.SHUFFLE_MODE_ALL)
        )
        assertEquals(
            AutoShuffleActions.QueueOrderCommand.SHUFFLE_REMAINING,
            AutoShuffleActions.resolveShuffleMode(PlaybackStateCompat.SHUFFLE_MODE_GROUP)
        )
        assertEquals(
            AutoShuffleActions.QueueOrderCommand.RESTORE_ORDER,
            AutoShuffleActions.resolveShuffleMode(PlaybackStateCompat.SHUFFLE_MODE_NONE)
        )
    }
}
