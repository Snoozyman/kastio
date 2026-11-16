// SPDX-License-Identifier: MIT OR Apache-2.0
package app.kastio.binding

import java.security.SecureRandom
import java.util.Base64

/** Pairing material and launch parameters (spec: "Exact authentication bytes"). */
object Pairing {
    private val random = SecureRandom()

    /** 32 random bytes. */
    fun newToken(): ByteArray = ByteArray(32).also(random::nextBytes)

    /** 16 random bytes as 32 lowercase hex characters. */
    fun newSessionId(): String =
        ByteArray(16).also(random::nextBytes).joinToString("") { "%02x".format(it.toInt() and 0xff) }

    /** `cast://host:port?b=ws&s=<session id>`. */
    fun connectUri(host: String, port: Int, sessionId: String): String = "cast://$host:$port?b=ws&s=$sessionId"

    /** The launch parameters JSON: `{"uri": ..., "token": <base64url, no padding>}`. */
    fun launchParams(uri: String, token: ByteArray): String {
        val encoded = Base64.getUrlEncoder().withoutPadding().encodeToString(token)
        return "{\"uri\":\"${escape(uri)}\",\"token\":\"$encoded\"}"
    }

    private fun escape(text: String): String = text.replace("\\", "\\\\").replace("\"", "\\\"")
}
