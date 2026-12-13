package com.aria.player

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AutoTitleFormatterTest {
    @Test
    fun scrollsOnlyInCarModeWhenVisualWidthExceedsRowOne() {
        val shortTitle = "I. Allegro con brio"
        val longTitle = "Act 2: \"Do not tell me, my beautiful beloved\" (Recitativo & Aria)"

        assertFalse(AutoTitleFormatter.shouldScrollTitle(shortTitle, isCarMode = true, scrollEnabled = true))
        assertFalse(AutoTitleFormatter.shouldScrollTitle(longTitle, isCarMode = false, scrollEnabled = true))
        assertFalse(AutoTitleFormatter.shouldScrollTitle(longTitle, isCarMode = true, scrollEnabled = false))
        assertTrue(AutoTitleFormatter.shouldScrollTitle(longTitle, isCarMode = true, scrollEnabled = true))

        // When scrolling is disabled in car mode, Row 1 truncates statically to fit one line
        val staticRow1 = AutoTitleFormatter.formatTitleAtOffset(
            longTitle,
            offset = 5,
            isCarMode = true,
            scrollEnabled = false
        )
        assertTrue(staticRow1.startsWith("Act 2:"))
        assertTrue(staticRow1.endsWith("…"))
        assertTrue(AutoTitleFormatter.visualWidth(staticRow1) <= AutoTitleFormatter.ROW1_MAX_VISUAL_WIDTH)
    }

    @Test
    fun proportionalWindowShowsMoreCharactersForNarrowTextWithoutOverflowing() {
        val narrowTitle = "Act 2: \"Do not tell me, my beautiful beloved\" — Recitativo & Aria"
        val window = AutoTitleFormatter.formatTitleAtOffset(narrowTitle, offset = 0, isCarMode = true)
        assertTrue("Expected >32 chars for narrow text, got ${window.length}: '$window'", window.length > 32)
        assertTrue(AutoTitleFormatter.visualWidth(window) <= AutoTitleFormatter.ROW1_MAX_VISUAL_WIDTH)

        val wideTitle = "SYMPHONY NO. 8 IN C MINOR, WAB 108 — FINALE (MODERATO)"
        val wideWindow = AutoTitleFormatter.formatTitleAtOffset(wideTitle, offset = 0, isCarMode = true)
        assertTrue(AutoTitleFormatter.visualWidth(wideWindow) <= AutoTitleFormatter.ROW1_MAX_VISUAL_WIDTH)
        assertTrue(wideWindow.length < window.length)
    }

    @Test
    fun placesComposerOnRowTwoAndPerformersOnRowThreeInCarMode() {
        val subtitle = AutoTitleFormatter.formatSubtitle(
            composer = "Wolfgang Amadeus Mozart",
            performers = "Carlo Maria Giulini / Philharmonia Orchestra / Eberhard Wächter",
            fallbackArtist = "Wolfgang Amadeus Mozart • Carlo Maria Giulini / Philharmonia Orchestra / Eberhard Wächter",
            isCarMode = true
        )
        assertEquals(
            "Wolfgang Amadeus Mozart\nCarlo Maria Giulini / Philharmonia Orchestra / Eberhard Wächter",
            subtitle
        )

        // Missing composer -> performers only (no blank row)
        assertEquals(
            "The Brodsky Quartet",
            AutoTitleFormatter.formatSubtitle("", "The Brodsky Quartet", "The Brodsky Quartet", isCarMode = true)
        )

        // Missing performers -> composer only
        assertEquals(
            "Johann Sebastian Bach",
            AutoTitleFormatter.formatSubtitle("Johann Sebastian Bach", "", "Johann Sebastian Bach", isCarMode = true)
        )

        // Non-car mode keeps single combined string
        assertEquals(
            "Wolfgang Amadeus Mozart • Carlo Maria Giulini",
            AutoTitleFormatter.formatSubtitle(
                "Wolfgang Amadeus Mozart",
                "Carlo Maria Giulini",
                "Wolfgang Amadeus Mozart • Carlo Maria Giulini",
                isCarMode = false
            )
        )
    }

    @Test
    fun handlesNonBmpUnicodeWithoutSplittingSurrogates() {
        val title = "𝄞 String Quartet No. 1 in D Major, Op. 25: II. Allegretto con slancio"
        val loopLen = AutoTitleFormatter.loopLength(title)
        for (offset in 0 until loopLen) {
            val window = AutoTitleFormatter.formatTitleAtOffset(title, offset = offset, isCarMode = true)
            assertTrue(AutoTitleFormatter.visualWidth(window) <= AutoTitleFormatter.ROW1_MAX_VISUAL_WIDTH)
            assertFalse(Character.isHighSurrogate(window.last()))
            assertFalse(Character.isLowSurrogate(window.first()))
        }
    }
}
