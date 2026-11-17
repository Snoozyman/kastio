// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import java.net.URI

/** Finding a playable stream in what the user shared. Pure, for tests. */
object MediaShare {
    private val URL = Regex("""https?://[^\s"'<>]+""")
    private val STREAM_PATH = Regex(""".*\.(m3u8|mpd|mp4)$""", RegexOption.IGNORE_CASE)

    /** The first web address in shared text ("Look at this: https://…"). */
    fun firstUrl(text: String): String? = URL.find(text)?.value?.trimEnd('.', ',', ')', ']')

    /** True for an HLS playlist, a DASH manifest or an MP4 file, judged by its path. */
    fun isStream(url: String): Boolean {
        val path = runCatching { URI(url).path }.getOrNull() ?: return false
        return STREAM_PATH.matches(path)
    }

    /** HLS and DASH beat MP4 when a page loads several (MP4s are often ads or previews). */
    fun better(current: String?, candidate: String): Boolean {
        if (current == null) return true
        val rank = { url: String -> if (url.substringBefore('?').endsWith(".mp4", ignoreCase = true)) 0 else 1 }
        return rank(candidate) > rank(current)
    }
}
