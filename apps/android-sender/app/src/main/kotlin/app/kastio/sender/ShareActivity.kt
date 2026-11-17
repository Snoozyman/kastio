// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.annotation.SuppressLint
import android.content.Intent
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.Toast
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.launch

/**
 * "Share → Kastio" from a browser: finds the video stream behind the shared
 * page and has the TV play it itself. A link that is already a stream goes
 * straight to the TV; otherwise the page loads in an invisible WebView and
 * the first HLS, DASH or MP4 request it makes is taken. DRM-protected
 * streams will not play on the TV.
 */
class ShareActivity : AppCompatActivity() {
    private val main = Handler(Looper.getMainLooper())
    private var web: WebView? = null
    private var found: String? = null
    private var sent = false
    private lateinit var dialog: AlertDialog

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val text = intent?.takeIf { it.action == Intent.ACTION_SEND }?.getStringExtra(Intent.EXTRA_TEXT).orEmpty()
        val url = MediaShare.firstUrl(text)
        if (url == null) {
            finishWith(getString(R.string.share_no_link))
            return
        }
        dialog = AlertDialog.Builder(this)
            .setTitle(R.string.share_title)
            .setMessage(R.string.share_finding)
            .setNegativeButton(android.R.string.cancel) { _, _ -> finish() }
            .setOnCancelListener { finish() }
            .show()
        if (MediaShare.isStream(url)) send(url) else sniff(url)
    }

    override fun onDestroy() {
        main.removeCallbacksAndMessages(null)
        web?.destroy()
        web = null
        if (::dialog.isInitialized) dialog.dismiss()
        super.onDestroy()
    }

    /** Loads the page off screen and watches its requests for a stream. */
    @SuppressLint("SetJavaScriptEnabled")
    private fun sniff(page: String) {
        val view = WebView(this)
        web = view
        view.settings.javaScriptEnabled = true
        view.settings.domStorageEnabled = true
        // Most players start only when allowed to autoplay.
        view.settings.mediaPlaybackRequiresUserGesture = false
        view.webViewClient = object : WebViewClient() {
            override fun shouldInterceptRequest(v: WebView, request: WebResourceRequest): WebResourceResponse? {
                val url = request.url.toString()
                if (MediaShare.isStream(url)) {
                    main.post { candidate(url) }
                }
                return null
            }
        }
        view.loadUrl(page)
        main.postDelayed({ if (!sent) found?.let(::send) ?: finishWith(getString(R.string.share_no_stream)) }, SNIFF_MS)
    }

    /** Keeps the best stream seen; HLS or DASH goes at once, an MP4 waits briefly for one. */
    private fun candidate(url: String) {
        if (sent || !MediaShare.better(found, url)) return
        found = url
        if (!url.substringBefore('?').endsWith(".mp4", ignoreCase = true)) {
            send(url)
        } else {
            main.postDelayed({ if (!sent) found?.let(::send) }, MP4_GRACE_MS)
        }
    }

    private fun send(url: String) {
        if (sent) return
        sent = true
        web?.stopLoading()
        dialog.setMessage(getString(R.string.share_sending))
        lifecycleScope.launch {
            try {
                val saved = Devices.load(this@ShareActivity)
                    ?: throw Launcher.LaunchException(getString(R.string.share_needs_tv))
                val device = Discovery.find(this@ShareActivity, saved.id)?.copy(name = saved.name, ssapKey = saved.ssapKey)
                    ?: DebugOverrides.fallback(saved)
                    ?: throw Launcher.LaunchException(getString(R.string.device_not_found, saved.name))
                Launcher.launchMedia(this@ShareActivity, device, url) {
                    main.post { dialog.setMessage(getString(R.string.tv_prompt, device.name)) }
                }
                finishWith(getString(R.string.share_playing, device.name))
            } catch (e: java.io.IOException) {
                Log.w(TAG, "share failed", e)
                finishWith(getString(R.string.cast_failed, e.message))
            }
        }
    }

    private fun finishWith(message: String) {
        Toast.makeText(this, message, Toast.LENGTH_LONG).show()
        finish()
    }

    private companion object {
        const val TAG = "Kastio"
        const val SNIFF_MS = 20_000L
        const val MP4_GRACE_MS = 3_000L
    }
}
