// SPDX-License-Identifier: MIT OR Apache-2.0
package app.kastio.binding

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class PairingTest {
    @Test
    fun sessionIdIs32LowercaseHex() {
        assertTrue(Pairing.newSessionId().matches(Regex("[0-9a-f]{32}")))
    }

    @Test
    fun tokenIs32Bytes() {
        assertEquals(32, Pairing.newToken().size)
    }

    @Test
    fun connectUriMatchesSpec() {
        assertEquals(
            "cast://192.168.0.20:47001?b=ws&s=00112233445566778899aabbccddeeff",
            Pairing.connectUri("192.168.0.20", 47001, "00112233445566778899aabbccddeeff"),
        )
    }

    @Test
    fun launchParamsUseBase64UrlWithoutPadding() {
        val token = ByteArray(32) { 0xfb.toByte() }
        assertEquals(
            "{\"uri\":\"cast://h:1?b=ws&s=x\",\"token\":\"-_v7-_v7-_v7-_v7-_v7-_v7-_v7-_v7-_v7-_v7-_s\"}",
            Pairing.launchParams("cast://h:1?b=ws&s=x", token),
        )
    }
}
