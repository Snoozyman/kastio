// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.app.Activity
import android.content.Context
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow

/** Builds from source sell nothing and never limit a cast. */
internal fun createStore(@Suppress("UNUSED_PARAMETER") context: Context): Store = FossStore

private object FossStore : Store {
    override val sellsUnlock = false
    override val unlocked: StateFlow<Boolean> = MutableStateFlow(true)
    override val price: StateFlow<String?> = MutableStateFlow(null)

    override fun buy(activity: Activity) = Unit

    override fun restore(onResult: (Boolean) -> Unit) = onResult(true)
}
