package com.aria.player

import android.support.v4.media.session.PlaybackStateCompat

internal object AutoShuffleActions {
    const val CUSTOM_ACTION_SHUFFLE_REMAINING = "com.aria.player.custom.SHUFFLE_QUEUE"
    const val CUSTOM_ACTION_RESTORE_ORDER = "com.aria.player.custom.RESTORE_ORDER"
    const val SHUFFLE_REMAINING_LABEL = "Shuffle Remaining"

    enum class QueueOrderCommand {
        SHUFFLE_REMAINING,
        RESTORE_ORDER,
    }

    data class CustomActionSpec(
        val action: String,
        val label: String,
    )

    fun nowPlayingShuffleAction(): CustomActionSpec = CustomActionSpec(
        action = CUSTOM_ACTION_SHUFFLE_REMAINING,
        label = SHUFFLE_REMAINING_LABEL,
    )

    fun resolveCustomAction(action: String?): QueueOrderCommand? = when (action) {
        CUSTOM_ACTION_SHUFFLE_REMAINING -> QueueOrderCommand.SHUFFLE_REMAINING
        CUSTOM_ACTION_RESTORE_ORDER -> QueueOrderCommand.RESTORE_ORDER
        else -> null
    }

    fun resolveShuffleMode(shuffleMode: Int): QueueOrderCommand = when (shuffleMode) {
        PlaybackStateCompat.SHUFFLE_MODE_NONE -> QueueOrderCommand.RESTORE_ORDER
        else -> QueueOrderCommand.SHUFFLE_REMAINING
    }
}
