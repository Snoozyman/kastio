// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.app.Activity
import android.content.Context
import android.util.Log
import androidx.datastore.preferences.core.booleanPreferencesKey
import androidx.datastore.preferences.core.edit
import com.android.billingclient.api.AcknowledgePurchaseParams
import com.android.billingclient.api.BillingClient
import com.android.billingclient.api.BillingClientStateListener
import com.android.billingclient.api.BillingFlowParams
import com.android.billingclient.api.BillingResult
import com.android.billingclient.api.PendingPurchasesParams
import com.android.billingclient.api.ProductDetails
import com.android.billingclient.api.Purchase
import com.android.billingclient.api.PurchasesUpdatedListener
import com.android.billingclient.api.QueryProductDetailsParams
import com.android.billingclient.api.QueryPurchasesParams
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking

/** The Google Play build: casts are limited until the unlock is bought. */
internal fun createStore(context: Context): Store = PlayStore(context)

/**
 * One non-consumable product through Google Play Billing. The unlock is
 * cached on the device so casts are not limited offline or while billing
 * connects; a query of Play's purchase history is authoritative and can lock
 * again (for example after a refund).
 */
internal class PlayStore(private val context: Context) :
    Store, PurchasesUpdatedListener, BillingClientStateListener {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val unlockedState = MutableStateFlow(runBlocking { context.settingsStore.data.first()[CACHED_UNLOCK] ?: false })
    private val priceState = MutableStateFlow<String?>(null)

    @Volatile private var details: ProductDetails? = null

    private val client = BillingClient.newBuilder(context)
        .setListener(this)
        .enablePendingPurchases(PendingPurchasesParams.newBuilder().enableOneTimeProducts().build())
        .enableAutoServiceReconnection()
        .build()

    override val sellsUnlock = true
    override val unlocked: StateFlow<Boolean> = unlockedState
    override val price: StateFlow<String?> = priceState

    init {
        client.startConnection(this)
    }

    override fun onBillingSetupFinished(result: BillingResult) {
        if (result.responseCode != BillingClient.BillingResponseCode.OK) {
            Log.i(TAG, "billing unavailable: ${result.debugMessage}")
            return
        }
        queryDetails()
        restore { }
    }

    // Reconnection is automatic (enableAutoServiceReconnection).
    override fun onBillingServiceDisconnected() = Unit

    override fun onPurchasesUpdated(result: BillingResult, purchases: MutableList<Purchase>?) {
        if (result.responseCode == BillingClient.BillingResponseCode.OK && purchases != null) {
            apply(purchases, authoritative = false)
        }
    }

    override fun buy(activity: Activity) {
        val product = details
        if (product == null) {
            // Not loaded yet (offline, or Play not ready); try again for the next tap.
            queryDetails()
            return
        }
        val params = BillingFlowParams.newBuilder()
            .setProductDetailsParamsList(
                listOf(BillingFlowParams.ProductDetailsParams.newBuilder().setProductDetails(product).build()),
            )
            .build()
        val result = client.launchBillingFlow(activity, params)
        if (result.responseCode != BillingClient.BillingResponseCode.OK) {
            Log.i(TAG, "billing flow not started: ${result.debugMessage}")
        }
    }

    override fun restore(onResult: (Boolean) -> Unit) {
        val params = QueryPurchasesParams.newBuilder().setProductType(BillingClient.ProductType.INAPP).build()
        client.queryPurchasesAsync(params) { result, purchases ->
            if (result.responseCode == BillingClient.BillingResponseCode.OK) {
                apply(purchases, authoritative = true)
            }
            onResult(unlockedState.value)
        }
    }

    private fun queryDetails() {
        val product = QueryProductDetailsParams.Product.newBuilder()
            .setProductId(UNLOCK_PRODUCT_ID)
            .setProductType(BillingClient.ProductType.INAPP)
            .build()
        client.queryProductDetailsAsync(QueryProductDetailsParams.newBuilder().setProductList(listOf(product)).build()) { result, found ->
            if (result.responseCode != BillingClient.BillingResponseCode.OK) return@queryProductDetailsAsync
            val unlock = found.productDetailsList.firstOrNull { it.productId == UNLOCK_PRODUCT_ID } ?: return@queryProductDetailsAsync
            details = unlock
            priceState.value = unlock.oneTimePurchaseOfferDetailsList?.firstOrNull()?.formattedPrice
        }
    }

    private fun apply(purchases: List<Purchase>, authoritative: Boolean) {
        val owned = purchases.filter { ownsUnlock(it.products, it.purchaseState) }
        // Play refunds purchases that stay unacknowledged for three days.
        owned.filterNot { it.isAcknowledged }.forEach { purchase ->
            client.acknowledgePurchase(
                AcknowledgePurchaseParams.newBuilder().setPurchaseToken(purchase.purchaseToken).build(),
            ) { result -> Log.i(TAG, "acknowledge: ${result.responseCode}") }
        }
        val unlocked = owned.isNotEmpty() || (!authoritative && unlockedState.value)
        if (unlocked != unlockedState.value) {
            unlockedState.value = unlocked
            scope.launch { context.settingsStore.edit { it[CACHED_UNLOCK] = unlocked } }
        }
    }

    companion object {
        private const val TAG = "Kastio"

        /** The non-consumable in-app product in Play Console. Never reuse or rename. */
        const val UNLOCK_PRODUCT_ID = "unlimited_casting"

        private val CACHED_UNLOCK = booleanPreferencesKey("unlocked")

        /** True for a completed purchase of the unlock; pending ones do not count yet. */
        fun ownsUnlock(products: List<String>, purchaseState: Int): Boolean =
            UNLOCK_PRODUCT_ID in products && purchaseState == Purchase.PurchaseState.PURCHASED
    }
}
