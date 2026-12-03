// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ReleaseCheckTest {
    @Test
    fun versionsParseFromTagsAndBuildNames() {
        assertEquals(Triple(1, 2, 3), ReleaseCheck.parse("v1.2.3"))
        assertEquals(Triple(0, 1, 0), ReleaseCheck.parse("0.1.0-foss"))
        for (bad in listOf("", "1.2", "1.2.3.4", "1.2.3-rc1", "1..3", "v1.2.x")) {
            assertNull(bad, ReleaseCheck.parse(bad))
        }
    }

    @Test
    fun onlyANewerReleaseIsOffered() {
        assertEquals(
            Release("0.2.0", "https://github.com/Snoozyman/kastio/releases/tag/v0.2.0"),
            ReleaseCheck.offer("0.1.0-foss", "v0.2.0"),
        )
        assertEquals(Release("0.10.0", "${ReleaseCheck.RELEASES}/tag/v0.10.0"), ReleaseCheck.offer("0.9.9-foss", "0.10.0"))
        assertNull(ReleaseCheck.offer("0.2.0-foss", "0.2.0"))
        assertNull(ReleaseCheck.offer("0.2.0-foss", "0.1.9"))
        assertNull(ReleaseCheck.offer("0.1.0-foss", null))
        assertNull(ReleaseCheck.offer("0.1.0-foss", "garbage"))
    }

    @Test
    fun theRedirectNamesTheLatestTag() {
        assertEquals("v0.2.0", ReleaseCheck.tagFromRedirect(302, "https://github.com/Snoozyman/kastio/releases/tag/v0.2.0"))
        assertEquals("v1.0.1", ReleaseCheck.tagFromRedirect(302, "https://github.com/a/b/releases/tag/v1.0.1?x=1"))
        // Without releases GitHub redirects to the list.
        assertNull(ReleaseCheck.tagFromRedirect(302, "https://github.com/Snoozyman/kastio/releases"))
        assertNull(ReleaseCheck.tagFromRedirect(200, "https://github.com/a/b/releases/tag/v1.0.0"))
        assertNull(ReleaseCheck.tagFromRedirect(302, null))
    }

    @Test
    fun aCheckIsDueDaily() {
        val day = 24L * 60 * 60
        assertTrue(ReleaseCheck.due(null, 1000))
        assertFalse(ReleaseCheck.due(1000, 1000 + day - 1))
        assertTrue(ReleaseCheck.due(1000, 1000 + day))
        assertTrue(ReleaseCheck.due(5000, 1000))
    }
}
