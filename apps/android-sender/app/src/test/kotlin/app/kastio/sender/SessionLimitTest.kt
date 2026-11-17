// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import kotlin.time.Duration.Companion.minutes
import kotlin.time.Duration.Companion.seconds
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class SessionLimitTest {
    @Test
    fun freeSessionIsTenMinutes() {
        assertEquals(10.minutes, SessionLimit.FREE_SESSION)
    }

    @Test
    fun lockedWarnsAtNineThenEndsAtTen() {
        assertEquals(
            listOf(9.minutes to SessionLimit.Step.WARN, 10.minutes to SessionLimit.Step.END),
            SessionLimit.schedule(unlocked = false),
        )
    }

    @Test
    fun unlockedHasNoLimit() {
        assertTrue(SessionLimit.schedule(unlocked = true).isEmpty())
    }

    @Test
    fun shortLimitSkipsWarning() {
        assertEquals(listOf(30.seconds to SessionLimit.Step.END), SessionLimit.schedule(false, 30.seconds))
    }
}
