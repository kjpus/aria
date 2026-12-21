package com.aria.player

import android.graphics.Paint
import android.graphics.Typeface

object AutoTitleFormatter {
    const val ROW1_MAX_VISUAL_WIDTH = 26.5f
    const val ROW2_MAX_VISUAL_WIDTH = 39.0f
    const val SCROLL_GAP = "   •   "
    const val INITIAL_HOLD_MS = 1500L
    const val STEP_MS = 380L

    data class AutoRowTexts(
        val row1: String,
        val row2: String
    )

    private class PaintMeasurer(bold: Boolean) {
        private val paint: Paint?
        private val unitWidth: Float

        init {
            var createdPaint: Paint? = null
            var unit = 0f
            try {
                val p = Paint().apply {
                    isAntiAlias = true
                    textSize = 100f
                    typeface = if (bold) Typeface.DEFAULT_BOLD else Typeface.DEFAULT
                }
                val measured = p.measureText("n")
                if (measured > 0f) {
                    createdPaint = p
                    unit = measured
                }
            } catch (_: Throwable) {
                // JVM unit test environment where android.graphics.Paint is not mocked
            }
            paint = createdPaint
            unitWidth = unit
        }

        fun measureEm(text: String): Float {
            if (text.isEmpty()) return 0f
            val p = paint
            if (p != null && unitWidth > 0f) {
                try {
                    val px = p.measureText(text)
                    if (px > 0f) {
                        return px / unitWidth
                    }
                } catch (_: Throwable) {
                    // Fall through to heuristic table
                }
            }
            return fallbackVisualWidth(text)
        }
    }

    private val boldMeasurer by lazy { PaintMeasurer(bold = true) }
    private val regularMeasurer by lazy { PaintMeasurer(bold = false) }

    fun normalizeTitle(title: String): String =
        title.replace(Regex("\\s+"), " ").trim()

    fun visualWidth(text: String, bold: Boolean = true): Float =
        if (bold) boldMeasurer.measureEm(text) else regularMeasurer.measureEm(text)

    /**
     * Resolves Row 1 (scrollable DISPLAY_TITLE) and Row 2 (static first line of DISPLAY_SUBTITLE)
     * in Android Auto car mode.
     *
     * When both a work name and a movement/part title are present, places whichever is visually
     * wider on Row 1 (so the longer string gets the scrolling marquee) and the shorter string on
     * static Row 2. On ties, keeps movement/title on Row 1 and work on Row 2.
     */
    fun resolveRow1AndRow2(
        workTitle: String,
        movementTitle: String,
        fallbackTitle: String,
        isCarMode: Boolean
    ): AutoRowTexts {
        val cleanFallback = normalizeTitle(fallbackTitle)
        if (!isCarMode) {
            return AutoRowTexts(row1 = cleanFallback, row2 = "")
        }
        val cleanWork = normalizeTitle(workTitle)
        val cleanTitle = normalizeTitle(movementTitle).ifEmpty { cleanFallback }
        if (cleanWork.isEmpty() || cleanWork.equals(cleanTitle, ignoreCase = true)) {
            return AutoRowTexts(row1 = cleanTitle, row2 = "")
        }
        val workIsLonger = visualWidth(cleanWork, bold = true) > visualWidth(cleanTitle, bold = true)
        return if (workIsLonger) {
            AutoRowTexts(row1 = cleanWork, row2 = cleanTitle)
        } else {
            AutoRowTexts(row1 = cleanTitle, row2 = cleanWork)
        }
    }

    fun shouldScrollTitle(
        title: String,
        isCarMode: Boolean,
        scrollEnabled: Boolean = true
    ): Boolean {
        if (!isCarMode || !scrollEnabled) return false
        val clean = normalizeTitle(title)
        return visualWidth(clean, bold = true) > ROW1_MAX_VISUAL_WIDTH
    }

    fun loopLength(title: String): Int {
        val clean = normalizeTitle(title)
        if (clean.isEmpty()) return 0
        val loop = clean + SCROLL_GAP
        return loop.codePointCount(0, loop.length)
    }

    fun formatTitleAtOffset(
        title: String,
        offset: Int,
        isCarMode: Boolean,
        scrollEnabled: Boolean = true
    ): String {
        val clean = normalizeTitle(title)
        if (!isCarMode) {
            return clean
        }
        if (visualWidth(clean, bold = true) <= ROW1_MAX_VISUAL_WIDTH) {
            return clean
        }
        if (!scrollEnabled) {
            return truncateByVisualWidth(clean, ROW1_MAX_VISUAL_WIDTH, bold = true)
        }
        val loop = clean + SCROLL_GAP
        val codePoints = loop.codePoints().toArray()
        val len = codePoints.size
        if (len == 0) return clean
        val normOffset = ((offset % len) + len) % len

        val sb = StringBuilder()
        var count = 0
        while (count < len) {
            val cp = codePoints[(normOffset + count) % len]
            val prevLen = sb.length
            sb.appendCodePoint(cp)
            if (count > 0 && visualWidth(sb.toString(), bold = true) > ROW1_MAX_VISUAL_WIDTH) {
                sb.setLength(prevLen)
                break
            }
            count++
        }
        return sb.toString()
    }

    fun formatSubtitle(
        row2Text: String,
        row3Credits: String,
        fallbackArtist: String,
        isCarMode: Boolean
    ): String {
        val cleanRow2 = normalizeTitle(row2Text)
        val cleanRow3 = row3Credits.trim()
        val cleanFallback = fallbackArtist.trim()

        if (!isCarMode) {
            return cleanFallback
        }

        if (cleanRow2.isNotEmpty() && cleanRow3.isNotEmpty()) {
            val row2 = truncateByVisualWidth(cleanRow2, ROW2_MAX_VISUAL_WIDTH, bold = false)
            return "$row2\n$cleanRow3"
        }
        if (cleanRow2.isNotEmpty()) {
            return cleanRow2
        }
        if (cleanRow3.isNotEmpty()) {
            return cleanRow3
        }
        return cleanFallback
    }

    private fun fallbackVisualWidth(text: String): Float {
        var total = 0f
        var i = 0
        while (i < text.length) {
            val cp = text.codePointAt(i)
            total += codePointWidth(cp)
            i += Character.charCount(cp)
        }
        return total
    }

    private fun codePointWidth(cp: Int): Float = when {
        cp == ' '.code -> 0.50f
        cp in intArrayOf(
            'i'.code, 'l'.code, 'I'.code, '|'.code, '!'.code, '.'.code,
            ','.code, ':'.code, ';'.code, '\''.code, '`'.code
        ) -> 0.45f
        cp in intArrayOf(
            't'.code, 'f'.code, 'r'.code, 'j'.code, '('.code, ')'.code,
            '['.code, ']'.code, '-'.code, '/'.code, '"'.code, '1'.code
        ) -> 0.65f
        cp == 'm'.code || cp == 'w'.code -> 1.55f
        cp == 'M'.code || cp == 'W'.code || cp == '—'.code -> 1.65f
        cp in 'A'.code..'Z'.code -> 1.25f
        cp >= 0x2E80 -> 1.55f
        else -> 1.0f
    }

    private fun truncateByVisualWidth(text: String, maxWidth: Float, bold: Boolean): String {
        if (visualWidth(text, bold) <= maxWidth) {
            return text
        }
        val ellipsisWidth = visualWidth("…", bold).coerceAtLeast(0.8f)
        val budget = (maxWidth - ellipsisWidth).coerceAtLeast(1.0f)
        val sb = StringBuilder()
        var i = 0
        while (i < text.length) {
            val cp = text.codePointAt(i)
            val prevLen = sb.length
            sb.appendCodePoint(cp)
            if (prevLen > 0 && visualWidth(sb.toString(), bold) > budget) {
                sb.setLength(prevLen)
                break
            }
            i += Character.charCount(cp)
        }
        val raw = sb.toString()
        val spaceIdx = raw.lastIndexOf(' ')
        val base = if (spaceIdx >= raw.length / 2) {
            raw.substring(0, spaceIdx)
        } else {
            raw
        }.trimEnd { ch -> ch.isWhitespace() || ch == ',' || ch == ':' || ch == ';' || ch == '-' || ch == '—' }
        return if (base.isEmpty()) "${raw.trimEnd()}…" else "$base…"
    }
}
