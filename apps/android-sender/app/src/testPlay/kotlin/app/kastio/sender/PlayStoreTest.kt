// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import com.android.billingclient.api.Purchase
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PlayStoreTest {
    @Test
    fun completedPurchaseUnlocks() {
        assertTrue(PlayStore.ownsUnlock(listOf("unlimited_casting"), Purchase.PurchaseState.PURCHASED))
    }

    @Test
    fun pendingPurchaseDoesNotUnlockYet() {
        assertFalse(PlayStore.ownsUnlock(listOf("unlimited_casting"), Purchase.PurchaseState.PENDING))
    }

    @Test
    fun otherProductDoesNotUnlock() {
        assertFalse(PlayStore.ownsUnlock(listOf("something_else"), Purchase.PurchaseState.PURCHASED))
    }

    @Test
    fun productIdMatchesPlayConsole() {
        assertTrue(PlayStore.UNLOCK_PRODUCT_ID == "unlimited_casting")
    }
}
