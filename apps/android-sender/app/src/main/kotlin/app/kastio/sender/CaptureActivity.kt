// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.Manifest
import android.content.pm.PackageManager
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.ContextCompat
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch

/**
 * Invisible step between the tile and the service: asks for missing
 * permissions, then for Android's screen-capture consent, which the system
 * requires for every session.
 */
class CaptureActivity : AppCompatActivity() {
    private val scope = MainScope()

    private val permissions =
        registerForActivityResult(ActivityResultContracts.RequestMultiplePermissions()) { askForCapture() }

    private val capture =
        registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
            val data = result.data
            if (result.resultCode == RESULT_OK && data != null) {
                CastService.start(this, result.resultCode, data)
            }
            finish()
        }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (savedInstanceState != null) return
        scope.launch {
            val settings = loadSettings()
            val wanted = buildList {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) add(Manifest.permission.POST_NOTIFICATIONS)
                if (settings.audio) add(Manifest.permission.RECORD_AUDIO)
            }
            val missing = wanted.filter {
                ContextCompat.checkSelfPermission(this@CaptureActivity, it) != PackageManager.PERMISSION_GRANTED
            }
            if (missing.isEmpty()) askForCapture() else permissions.launch(missing.toTypedArray())
        }
    }

    override fun onDestroy() {
        scope.cancel()
        super.onDestroy()
    }

    private fun askForCapture() {
        val manager = getSystemService(MediaProjectionManager::class.java)
        capture.launch(manager.createScreenCaptureIntent())
    }
}
