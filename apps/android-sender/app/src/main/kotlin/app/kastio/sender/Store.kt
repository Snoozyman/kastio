// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.app.Activity
import android.content.Context
import kotlin.time.Duration
import kotlin.time.Duration.Companion.minutes
import kotlinx.coroutines.flow.StateFlow

/**
 * What the build sells. The play flavour sells one unlock through Google
 * Play; the foss flavour sells nothing and is always unlocked. Each flavour
 * provides `createStore` in its own source set, so nothing outside `src/play`
 * refers to the billing library. The unlock is honour-based by design.
 */
interface Store {
    /** False in builds without a purchase: the Unlock row is hidden. */
    val sellsUnlock: Boolean

    /** True once casts are no longer limited. */
    val unlocked: StateFlow<Boolean>

    /** The unlock's price as the store formats it, once known. */
    val price: StateFlow<String?>

    /** Opens the store's purchase flow. */
    fun buy(activity: Activity)

    /** Asks the store again which purchases this account owns; [onResult] gets the unlock state, on any thread. */
    fun restore(onResult: (Boolean) -> Unit)

    companion object {
        @Volatile private var instance: Store? = null

        fun get(context: Context): Store =
            instance ?: synchronized(this) {
                instance ?: createStore(context.applicationContext).also { instance = it }
            }
    }
}

/** The free session limit. */
object SessionLimit {
    /** Without the unlock, a cast session ends after this long. */
    val FREE_SESSION: Duration = 10.minutes

    /** The cast notification warns this long before a free session ends. */
    val WARNING_BEFORE: Duration = 1.minutes

    enum class Step { WARN, END }

    /** What happens when, counted from the start of streaming. Nothing when unlocked. */
    fun schedule(unlocked: Boolean, limit: Duration = FREE_SESSION): List<Pair<Duration, Step>> = when {
        unlocked -> emptyList()
        limit > WARNING_BEFORE -> listOf(limit - WARNING_BEFORE to Step.WARN, limit to Step.END)
        else -> listOf(limit to Step.END)
    }
}
