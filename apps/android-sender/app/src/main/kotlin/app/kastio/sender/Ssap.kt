// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.net.Network
import java.io.Closeable
import java.io.IOException
import java.net.InetSocketAddress
import java.net.Socket
import java.security.cert.X509Certificate
import javax.net.ssl.SSLSocket
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject

/**
 * LG's second-screen API (SSAP), as verified on a webOS 22 TV: JSON over
 * `wss://<tv>:3001` (the plain port 3000 is closed on current firmware).
 * The TV asks the user once to allow the phone and then hands out a client
 * key, which later connections present instead of prompting.
 */
object Ssap {
    const val PORT = 3001
    const val NATIVE_RECEIVER = "app.kastio.receiver.native"
    const val WEB_RECEIVER = "app.kastio.receiver"
    const val HOME = "com.webos.app.home"

    const val LIST_LAUNCH_POINTS = "ssap://com.webos.applicationManager/listLaunchPoints"
    const val FOREGROUND_APP = "ssap://com.webos.applicationManager/getForegroundAppInfo"
    const val LAUNCH = "ssap://system.launcher/launch"

    private const val REGISTER_ID = "register_0"

    /** What the TV shows in its prompt and which calls the phone may make. */
    private fun manifest(): JSONObject = JSONObject()
        .put("manifestVersion", 1)
        .put("appVersion", BuildConfig.VERSION_NAME)
        .put("appId", BuildConfig.APPLICATION_ID)
        .put("vendorId", "kastio")
        .put("localizedAppNames", JSONObject().put("", "Kastio"))
        .put("permissions", JSONArray(listOf("LAUNCH", "READ_INSTALLED_APPS", "READ_RUNNING_APPS")))

    fun registerMessage(clientKey: String?): String {
        val payload = JSONObject()
            .put("forcePairing", false)
            .put("pairingType", "PROMPT")
            .put("manifest", manifest())
        if (clientKey != null) payload.put("client-key", clientKey)
        return JSONObject().put("type", "register").put("id", REGISTER_ID).put("payload", payload).toString()
    }

    fun requestMessage(id: String, uri: String, payload: JSONObject?): String {
        val message = JSONObject().put("type", "request").put("id", id).put("uri", uri)
        if (payload != null) message.put("payload", payload)
        return message.toString()
    }

    fun launchPayload(appId: String, params: JSONObject?): JSONObject {
        val payload = JSONObject().put("id", appId)
        if (params != null) payload.put("params", params)
        return payload
    }

    /** One step of registration, read from a message with the register id. */
    sealed interface RegisterStep {
        /** The TV is showing its prompt; the user must accept with the remote. */
        data object Prompting : RegisterStep

        data class Registered(val clientKey: String) : RegisterStep

        data class Refused(val reason: String) : RegisterStep

        /** Not about registration, or an acknowledgement without news. */
        data object Other : RegisterStep
    }

    fun registerStep(message: JSONObject): RegisterStep {
        if (message.optString("id") != REGISTER_ID) return RegisterStep.Other
        val payload = message.optJSONObject("payload")
        return when (message.optString("type")) {
            "registered" -> payload?.optString("client-key")?.takeIf { it.isNotEmpty() }
                ?.let { RegisterStep.Registered(it) }
                ?: RegisterStep.Refused("registered without a client key")
            "error" -> RegisterStep.Refused(message.optString("error", "refused"))
            "response" -> if (payload?.optString("pairingType") == "PROMPT") RegisterStep.Prompting else RegisterStep.Other
            else -> RegisterStep.Other
        }
    }

    /** The receiver to launch: the native one when installed, else the web one. */
    fun pickReceiver(launchPoints: JSONObject): String? {
        val points = launchPoints.optJSONArray("launchPoints") ?: return null
        val ids = (0 until points.length()).mapNotNull { points.optJSONObject(it)?.optString("id") }.toSet()
        return listOf(NATIVE_RECEIVER, WEB_RECEIVER).firstOrNull { it in ids }
    }

    /** True for apps worth switching back to when the cast ends. */
    fun isRestorable(appId: String?): Boolean =
        !appId.isNullOrEmpty() && appId != HOME && appId != NATIVE_RECEIVER && appId != WEB_RECEIVER
}

class SsapException(message: String) : IOException(message)

/** One SSAP connection. Blocking; call from an I/O thread. */
class SsapClient private constructor(private val socket: SSLSocket, private val ws: WebSocket) : Closeable {
    private var nextId = 1

    /**
     * Registers, prompting on the TV when [clientKey] is null or no longer
     * accepted. Returns the client key to keep for next time.
     */
    fun register(clientKey: String?, onPrompt: () -> Unit): String {
        ws.sendText(Ssap.registerMessage(clientKey))
        while (true) {
            when (val step = Ssap.registerStep(receive())) {
                Ssap.RegisterStep.Prompting -> {
                    onPrompt()
                    socket.soTimeout = PROMPT_TIMEOUT_MS
                }
                is Ssap.RegisterStep.Registered -> {
                    socket.soTimeout = REPLY_TIMEOUT_MS
                    return step.clientKey
                }
                is Ssap.RegisterStep.Refused -> throw SsapException("the TV did not allow Kastio: ${step.reason}")
                Ssap.RegisterStep.Other -> Unit
            }
        }
    }

    /** Sends a request and returns the reply's payload. */
    fun request(uri: String, payload: JSONObject? = null): JSONObject {
        val id = "req_${nextId++}"
        ws.sendText(Ssap.requestMessage(id, uri, payload))
        while (true) {
            val message = receive()
            if (message.optString("id") != id) continue
            if (message.optString("type") == "error") throw SsapException("$uri failed: ${message.optString("error")}")
            val reply = message.optJSONObject("payload") ?: JSONObject()
            if (!reply.optBoolean("returnValue", true)) throw SsapException("$uri failed: ${reply.optString("errorText")}")
            return reply
        }
    }

    fun foregroundApp(): String? = request(Ssap.FOREGROUND_APP).optString("appId").takeIf { it.isNotEmpty() }

    fun receiverId(): String? = Ssap.pickReceiver(request(Ssap.LIST_LAUNCH_POINTS))

    fun launch(appId: String, params: JSONObject? = null) {
        request(Ssap.LAUNCH, Ssap.launchPayload(appId, params))
    }

    private fun receive(): JSONObject = try {
        JSONObject(ws.receiveText())
    } catch (e: JSONException) {
        throw SsapException("bad message from the TV: ${e.message}")
    }

    override fun close() = ws.close()

    companion object {
        private const val CONNECT_TIMEOUT_MS = 3000
        private const val REPLY_TIMEOUT_MS = 5000
        private const val PROMPT_TIMEOUT_MS = 60_000

        fun connect(network: Network?, host: String): SsapClient {
            val plain = network?.socketFactory?.createSocket() ?: Socket()
            try {
                plain.connect(InetSocketAddress(host, Ssap.PORT), CONNECT_TIMEOUT_MS)
                val tls = LgTvTls.socketFactory.createSocket(plain, host, Ssap.PORT, true) as SSLSocket
                tls.soTimeout = REPLY_TIMEOUT_MS
                // Verifies the chain against LG's CA; the name check follows.
                tls.startHandshake()
                val leaf = tls.session.peerCertificates.firstOrNull() as? X509Certificate
                    ?: throw SsapException("the TV sent no certificate")
                LgTvTls.checkTvName(leaf)
                return SsapClient(tls, WebSocket.open(tls.inputStream, tls.outputStream, "$host:${Ssap.PORT}", tls))
            } catch (e: IOException) {
                plain.close()
                throw e
            } catch (e: java.security.cert.CertificateException) {
                plain.close()
                throw SsapException("the TV's certificate was not accepted: ${e.message}")
            }
        }
    }
}
