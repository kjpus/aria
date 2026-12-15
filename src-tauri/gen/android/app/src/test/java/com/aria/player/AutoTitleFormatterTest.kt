package com.aria.player

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AutoTitleFormatterTest {
    @Test
    fun shortMovementDoesNotScrollAndFitsOnRowOne() {
        val movement = "II. Fuga. Allegro"
        assertFalse(AutoTitleFormatter.shouldScrollTitle(movement, isCarMode = true, scrollEnabled = true))
        assertEquals(
            movement,
            AutoTitleFormatter.formatTitleAtOffset(movement, offset = 3, isCarMode = true, scrollEnabled = true)
        )
    }

    @Test
    fun longTitleScrollsOnlyWhenEnabledInCarModeAndNeverExceedsRowOneBudget() {
        val longTitle = "The Woman without a Shadow, Op. 65 (Die Frau ohne Schatten)"

        assertFalse(AutoTitleFormatter.shouldScrollTitle(longTitle, isCarMode = false, scrollEnabled = true))
        assertFalse(AutoTitleFormatter.shouldScrollTitle(longTitle, isCarMode = true, scrollEnabled = false))
        assertTrue(AutoTitleFormatter.shouldScrollTitle(longTitle, isCarMode = true, scrollEnabled = true))

        val scrolled = AutoTitleFormatter.formatTitleAtOffset(longTitle, offset = 0, isCarMode = true, scrollEnabled = true)
        assertTrue(AutoTitleFormatter.visualWidth(scrolled, bold = true) <= AutoTitleFormatter.ROW1_MAX_VISUAL_WIDTH)
        // Must stop before wrapping a trailing digit onto line 2
        assertFalse(scrolled.contains("Op. 6"))

        val staticRow1 = AutoTitleFormatter.formatTitleAtOffset(longTitle, offset = 5, isCarMode = true, scrollEnabled = false)
        assertTrue(staticRow1.startsWith("The Woman"))
        assertTrue(staticRow1.endsWith("…"))
        assertTrue(AutoTitleFormatter.visualWidth(staticRow1, bold = true) <= AutoTitleFormatter.ROW1_MAX_VISUAL_WIDTH)
    }

    @Test
    fun formatsRowTwoWorkNameAndRowThreeCreditsInCarMode() {
        val work = "Sonata No. 1 for Solo Violin in G Minor, BWV 1001"
        val row3 = "Bach / Milstein"
        val subtitle = AutoTitleFormatter.formatSubtitle(
            workTitle = work,
            row3Credits = row3,
            fallbackArtist = "Johann Sebastian Bach • Nathan Milstein",
            isCarMode = true
        )
        val lines = subtitle.split('\n')
        assertEquals(2, lines.size)
        assertTrue(AutoTitleFormatter.visualWidth(lines[0], bold = false) <= AutoTitleFormatter.ROW2_MAX_VISUAL_WIDTH)
        assertTrue(lines[0].startsWith("Sonata No. 1 for Solo Violin"))
        assertEquals(row3, lines[1])

        // Standalone work (empty workTitle) places credits directly without blank line
        assertEquals(
            "Strauss / Solti / Runkel / Vienna Philharmonic",
            AutoTitleFormatter.formatSubtitle(
                workTitle = "",
                row3Credits = "Strauss / Solti / Runkel / Vienna Philharmonic",
                fallbackArtist = "Richard Strauss • Sir Georg Solti",
                isCarMode = true
            )
        )

        // Outside car mode, keeps fallback artist string untouched
        assertEquals(
            "Johann Sebastian Bach • Nathan Milstein",
            AutoTitleFormatter.formatSubtitle(
                workTitle = work,
                row3Credits = row3,
                fallbackArtist = "Johann Sebastian Bach • Nathan Milstein",
                isCarMode = false
            )
        )
    }

    @Test
    fun handlesNonBmpUnicodeWithoutSplittingSurrogates() {
        val title = "𝄞 String Quartet No. 1 in D Major, Op. 25: II. Allegretto con slancio"
        val loopLen = AutoTitleFormatter.loopLength(title)
        for (offset in 0 until loopLen) {
            val window = AutoTitleFormatter.formatTitleAtOffset(title, offset = offset, isCarMode = true, scrollEnabled = true)
            assertTrue(AutoTitleFormatter.visualWidth(window, bold = true) <= AutoTitleFormatter.ROW1_MAX_VISUAL_WIDTH)
            assertFalse(Character.isHighSurrogate(window.last()))
            assertFalse(Character.isLowSurrogate(window.first()))
        }
    }
}
