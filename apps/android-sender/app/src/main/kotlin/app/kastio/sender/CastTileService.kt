// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.annotation.SuppressLint
import android.app.PendingIntent
import android.content.Intent
import android.os.Build
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking

/** The Quick Settings tile: tap to start casting, tap again to stop. */
class CastTileService : TileService() {
    private var scope: CoroutineScope? = null

    override fun onStartListening() {
        scope = MainScope().also { s -> s.launch { CastService.state.collect(::render) } }
    }

    override fun onStopListening() {
        scope?.cancel()
        scope = null
    }

    override fun onClick() {
        if (CastService.state.value != CastState.IDLE) {
            startService(Intent(this, CastService::class.java).setAction(CastService.ACTION_STOP))
            return
        }
        val saved = runBlocking { Devices.load(this@CastTileService) }
        val intent = if (saved == null) {
            // Nothing to cast to yet: open the device list.
            Intent(this, SettingsActivity::class.java).putExtra(SettingsActivity.EXTRA_PICK, true)
        } else {
            Intent(this, CaptureActivity::class.java)
        }.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            startActivityAndCollapse(PendingIntent.getActivity(this, 0, intent, PendingIntent.FLAG_IMMUTABLE))
        } else {
            startLegacy(intent)
        }
    }

    // Before Android 14 the PendingIntent variant does not exist; this branch
    // only runs there.
    @SuppressLint("StartActivityAndCollapseDeprecated")
    @Suppress("DEPRECATION")
    private fun startLegacy(intent: Intent) = startActivityAndCollapse(intent)

    private fun render(state: CastState) {
        val tile = qsTile ?: return
        tile.state = if (state == CastState.IDLE) Tile.STATE_INACTIVE else Tile.STATE_ACTIVE
        tile.subtitle = when (state) {
            CastState.IDLE -> null
            CastState.WAITING -> getString(R.string.tile_waiting)
            CastState.STREAMING -> getString(R.string.tile_streaming)
        }
        tile.updateTile()
    }
}
