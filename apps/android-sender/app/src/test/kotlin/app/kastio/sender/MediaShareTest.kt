// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class MediaShareTest {
    @Test
    fun firstUrlFindsLinkInSharedText() {
        assertEquals("https://example.org/watch?v=1", MediaShare.firstUrl("Look at this: https://example.org/watch?v=1."))
    }

    @Test
    fun firstUrlIsNullWithoutLink() {
        assertNull(MediaShare.firstUrl("no link here"))
    }

    @Test
    fun hlsPlaylistIsStream() {
        assertTrue(MediaShare.isStream("https://cdn.example.org/live/master.m3u8?token=abc"))
    }

    @Test
    fun dashManifestIsStream() {
        assertTrue(MediaShare.isStream("https://cdn.example.org/v/manifest.MPD"))
    }

    @Test
    fun pageIsNotStream() {
        assertFalse(MediaShare.isStream("https://example.org/watch?v=m3u8"))
    }

    @Test
    fun hlsBeatsMp4() {
        assertTrue(MediaShare.better("https://ads.example.org/pre.mp4", "https://cdn.example.org/a.m3u8"))
    }

    @Test
    fun mp4DoesNotReplaceHls() {
        assertFalse(MediaShare.better("https://cdn.example.org/a.m3u8", "https://ads.example.org/pre.mp4"))
    }
}
