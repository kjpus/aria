package com.aria.player

object AutoTitleFormatter {
    const val ROW1_MAX_VISUAL_WIDTH = 30.0f
    const val ROW2_MAX_CHARS = 42
    const val SCROLL_GAP = "   •   "
    const val INITIAL_HOLD_MS = 1500L
    const val STEP_MS = 380L

    fun normalizeTitle(title: String): String =
        title.replace(Regex("\\s+"), " ").trim()

    fun visualWidth(text: String): Float {
        var total = 0f
        var i = 0
        while (i < text.length) {
            val cp = text.codePointAt(i)
            total += codePointWidth(cp)
            i += Character.charCount(cp)
        }
        return total
    }

    fun shouldScrollTitle(
        title: String,
        isCarMode: Boolean,
        scrollEnabled: Boolean = true
    ): Boolean {
        if (!isCarMode || !scrollEnabled) return false
        val clean = normalizeTitle(title)
        return visualWidth(clean) > ROW1_MAX_VISUAL_WIDTH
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
        if (visualWidth(clean) <= ROW1_MAX_VISUAL_WIDTH) {
            return clean
        }
        if (!scrollEnabled) {
            return truncateByVisualWidth(clean, ROW1_MAX_VISUAL_WIDTH)
        }
        val loop = clean + SCROLL_GAP
        val codePoints = loop.codePoints().toArray()
        val len = codePoints.size
        if (len == 0) return clean
        val normOffset = ((offset % len) + len) % len

        val sb = StringBuilder()
        var width = 0f
        var count = 0
        while (count < len) {
            val cp = codePoints[(normOffset + count) % len]
            val w = codePointWidth(cp)
            if (count > 0 && width + w > ROW1_MAX_VISUAL_WIDTH) {
                break
            }
            sb.appendCodePoint(cp)
            width += w
            count++
        }
        return sb.toString()
    }

    fun formatSubtitle(
        composer: String,
        performers: String,
        fallbackArtist: String,
        isCarMode: Boolean
    ): String {
        val cleanComposer = composer.trim()
        val cleanPerformers = performers.trim()
        val cleanFallback = fallbackArtist.trim()

        if (!isCarMode) {
            return cleanFallback
        }

        if (cleanComposer.isNotEmpty() && cleanPerformers.isNotEmpty()) {
            val row2 = truncateSingleLine(cleanComposer, ROW2_MAX_CHARS)
            return "$row2\n$cleanPerformers"
        }
        if (cleanComposer.isNotEmpty()) {
            return cleanComposer
        }
        if (cleanPerformers.isNotEmpty()) {
            return cleanPerformers
        }
        if (cleanFallback.contains(" • ")) {
            val parts = cleanFallback.split(" • ", limit = 2)
            val comp = parts[0].trim()
            val perf = parts.getOrNull(1)?.trim().orEmpty()
            if (comp.isNotEmpty() && perf.isNotEmpty()) {
                return "${truncateSingleLine(comp, ROW2_MAX_CHARS)}\n$perf"
            }
        }
        return cleanFallback
    }

    private fun codePointWidth(cp: Int): Float = when {
        cp == ' '.code -> 0.45f
        cp in intArrayOf(
            'i'.code, 'l'.code, 'I'.code, '|'.code, '!'.code, '.'.code,
            ','.code, ':'.code, ';'.code, '\''.code, '`'.code
        ) -> 0.45f
        cp in intArrayOf(
            't'.code, 'f'.code, 'r'.code, 'j'.code, '('.code, ')'.code,
            '['.code, ']'.code, '-'.code, '/'.code, '"'.code, '1'.code
        ) -> 0.65f
        cp == 'm'.code || cp == 'w'.code -> 1.45f
        cp == 'M'.code || cp == 'W'.code || cp == '—'.code -> 1.55f
        cp in 'A'.code..'Z'.code -> 1.2f
        cp >= 0x2E80 -> 1.5f
        else -> 1.0f
    }

    private fun truncateByVisualWidth(text: String, maxWidth: Float): String {
        val budget = (maxWidth - 1.0f).coerceAtLeast(1.0f)
        val sb = StringBuilder()
        var width = 0f
        var i = 0
        while (i < text.length) {
            val cp = text.codePointAt(i)
            val w = codePointWidth(cp)
            if (sb.isNotEmpty() && width + w > budget) {
                break
            }
            sb.appendCodePoint(cp)
            width += w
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

    private fun truncateSingleLine(text: String, maxChars: Int): String {
        if (text.codePointCount(0, text.length) <= maxChars) {
            return text
        }
        val endIndex = text.offsetByCodePoints(0, (maxChars - 1).coerceAtLeast(1))
        val slice = text.substring(0, endIndex)
        val spaceIdx = slice.lastIndexOf(' ')
        val base = if (spaceIdx >= maxChars / 2) {
            slice.substring(0, spaceIdx)
        } else {
            slice
        }.trimEnd { ch -> ch.isWhitespace() || ch == ',' || ch == ':' || ch == ';' || ch == '-' || ch == '—' }
        return if (base.isEmpty()) "${slice.trimEnd()}…" else "$base…"
    }
}
