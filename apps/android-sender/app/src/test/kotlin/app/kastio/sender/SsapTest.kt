// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.io.EOFException
import java.security.cert.CertificateException
import java.security.cert.CertificateFactory
import java.security.cert.X509Certificate
import java.util.Random
import org.json.JSONObject
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class LgTvTlsTest {
    private fun certificate(resource: String): X509Certificate {
        val pem = requireNotNull(javaClass.classLoader?.getResource(resource)).readText()
        val body = pem.substring(pem.indexOf("-----BEGIN"))
        return CertificateFactory.getInstance("X.509").generateCertificate(body.byteInputStream()) as X509Certificate
    }

    private fun tvCertificate() = certificate("lg-tv-ssg.pem")

    @Test
    fun trustsChainFromTv() {
        // Throws if the TV's certificate does not chain to the pinned CA.
        LgTvTls.trustManager.checkServerTrusted(arrayOf(tvCertificate(), LgTvTls.caCertificate), "ECDHE_RSA")
    }

    @Test
    fun trustsTvCertificateAlone() {
        LgTvTls.trustManager.checkServerTrusted(arrayOf(tvCertificate()), "ECDHE_RSA")
    }

    /** Another device on the network copying the TV's name with its own certificate. */
    @Test(expected = CertificateException::class)
    fun distrustsImpostorWithTvName() {
        LgTvTls.trustManager.checkServerTrusted(arrayOf(certificate("impostor-tv.pem")), "ECDHE_RSA")
    }

    @Test
    fun acceptsTvName() {
        LgTvTls.checkTvName(tvCertificate())
    }

    @Test(expected = CertificateException::class)
    fun rejectsOtherName() {
        LgTvTls.checkTvName(LgTvTls.caCertificate)
    }
}

class WebSocketTest {
    @Test
    fun acceptMatchesRfcExample() {
        assertEquals("s3pPLMBiTxaQ9kYGzzhZRbK+xOo=", WebSocket.acceptFor("dGhlIHNhbXBsZSBub25jZQ=="))
    }

    @Test(expected = WebSocket.ProtocolException::class)
    fun handshakeRejectsWrongAccept() {
        WebSocket.checkHandshake("HTTP/1.1 101 Switching Protocols\r\nSec-WebSocket-Accept: nope", "dGhlIHNhbXBsZSBub25jZQ==")
    }

    @Test
    fun handshakeAcceptsRightAccept() {
        WebSocket.checkHandshake(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nsec-websocket-accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=",
            "dGhlIHNhbXBsZSBub25jZQ==",
        )
    }

    private fun unmask(frame: ByteArray, headerLength: Int): ByteArray {
        val mask = frame.copyOfRange(headerLength, headerLength + 4)
        return ByteArray(frame.size - headerLength - 4) { i -> (frame[headerLength + 4 + i].toInt() xor mask[i % 4].toInt()).toByte() }
    }

    @Test
    fun clientFrameIsMaskedText() {
        val frame = WebSocket.encodeClientFrame(WebSocket.OP_TEXT, "hi".toByteArray(), Random(1))
        assertEquals(listOf(0x81, 0x82), listOf(frame[0].toInt() and 0xff, frame[1].toInt() and 0xff))
    }

    @Test
    fun clientFramePayloadUnmasks() {
        val frame = WebSocket.encodeClientFrame(WebSocket.OP_TEXT, "hello".toByteArray(), Random(1))
        assertArrayEquals("hello".toByteArray(), unmask(frame, 2))
    }

    @Test
    fun clientFrameUses16BitLength() {
        val payload = ByteArray(300) { 7 }
        val frame = WebSocket.encodeClientFrame(WebSocket.OP_TEXT, payload, Random(1))
        assertArrayEquals(payload, unmask(frame, 4))
    }

    private fun serverFrame(fin: Boolean, opcode: Int, payload: ByteArray): ByteArray {
        val out = ByteArrayOutputStream()
        out.write((if (fin) 0x80 else 0) or opcode)
        when {
            payload.size < 126 -> out.write(payload.size)
            payload.size < 65536 -> {
                out.write(126)
                out.write(payload.size ushr 8)
                out.write(payload.size and 0xff)
            }
            else -> {
                out.write(127)
                for (shift in 56 downTo 0 step 8) out.write(((payload.size.toLong() ushr shift) and 0xff).toInt())
            }
        }
        out.write(payload)
        return out.toByteArray()
    }

    @Test
    fun readsLargeServerFrame() {
        val payload = ByteArray(70_000) { (it % 251).toByte() }
        val frame = WebSocket.readFrame(DataInputStream(ByteArrayInputStream(serverFrame(true, 1, payload))))
        assertArrayEquals(payload, frame.payload)
    }

    @Test(expected = WebSocket.ProtocolException::class)
    fun rejectsMaskedServerFrame() {
        WebSocket.readFrame(DataInputStream(ByteArrayInputStream(byteArrayOf(0x81.toByte(), 0x81.toByte(), 0, 0, 0, 0, 0))))
    }

    @Test
    fun joinsFragmentsAndAnswersPing() {
        val input = ByteArrayInputStream(
            serverFrame(false, WebSocket.OP_TEXT, "{\"a\":".toByteArray()) +
                serverFrame(true, WebSocket.OP_PING, "p".toByteArray()) +
                serverFrame(true, WebSocket.OP_CONTINUATION, "1}".toByteArray()),
        )
        val output = ByteArrayOutputStream()
        val ws = WebSocket.overStreams(input, output)
        assertEquals("{\"a\":1}", ws.receiveText())
    }

    @Test
    fun pingGetsPong() {
        val input = ByteArrayInputStream(
            serverFrame(true, WebSocket.OP_PING, "p".toByteArray()) + serverFrame(true, WebSocket.OP_TEXT, "x".toByteArray()),
        )
        val output = ByteArrayOutputStream()
        WebSocket.overStreams(input, output).receiveText()
        assertEquals(0x80 or WebSocket.OP_PONG, output.toByteArray()[0].toInt() and 0xff)
    }

    @Test(expected = EOFException::class)
    fun closeFrameEndsReading() {
        WebSocket.overStreams(ByteArrayInputStream(serverFrame(true, WebSocket.OP_CLOSE, ByteArray(0))), ByteArrayOutputStream())
            .receiveText()
    }
}

class SsapMessagesTest {
    @Test
    fun registerCarriesKnownKey() {
        val payload = JSONObject(Ssap.registerMessage("abc")).getJSONObject("payload")
        assertEquals("abc", payload.getString("client-key"))
    }

    @Test
    fun registerWithoutKeyPrompts() {
        val payload = JSONObject(Ssap.registerMessage(null)).getJSONObject("payload")
        assertEquals("PROMPT" to false, payload.getString("pairingType") to payload.has("client-key"))
    }

    @Test
    fun registerAsksForLaunchPermission() {
        val permissions = JSONObject(Ssap.registerMessage(null)).getJSONObject("payload")
            .getJSONObject("manifest").getJSONArray("permissions")
        assertTrue((0 until permissions.length()).any { permissions.getString(it) == "LAUNCH" })
    }

    @Test
    fun launchPayloadNestsParams() {
        val params = JSONObject().put("uri", "cast://h:1?b=ws&s=x").put("token", "t")
        assertEquals("t", Ssap.launchPayload(Ssap.NATIVE_RECEIVER, params).getJSONObject("params").getString("token"))
    }

    /** The two register replies as a webOS 22 TV sent them (2026-11-17). */
    @Test
    fun promptReplyIsPrompting() {
        val reply = JSONObject("""{"type":"response","id":"register_0","payload":{"pairingType":"PROMPT","returnValue":true}}""")
        assertEquals(Ssap.RegisterStep.Prompting, Ssap.registerStep(reply))
    }

    @Test
    fun registeredReplyCarriesKey() {
        val reply = JSONObject("""{"type":"registered","id":"register_0","payload":{"client-key":"k1"}}""")
        assertEquals(Ssap.RegisterStep.Registered("k1"), Ssap.registerStep(reply))
    }

    @Test
    fun errorReplyIsRefused() {
        val reply = JSONObject("""{"type":"error","id":"register_0","error":"403 User denied access"}""")
        assertEquals(Ssap.RegisterStep.Refused("403 User denied access"), Ssap.registerStep(reply))
    }

    @Test
    fun otherIdIsIgnored() {
        assertEquals(Ssap.RegisterStep.Other, Ssap.registerStep(JSONObject("""{"type":"registered","id":"req_1"}""")))
    }

    private fun points(vararg ids: String) = JSONObject().put(
        "launchPoints",
        org.json.JSONArray(ids.map { JSONObject().put("id", it).put("title", "x") }),
    )

    @Test
    fun prefersNativeReceiver() {
        assertEquals(Ssap.NATIVE_RECEIVER, Ssap.pickReceiver(points("youtube.leanback.v4", Ssap.WEB_RECEIVER, Ssap.NATIVE_RECEIVER)))
    }

    @Test
    fun fallsBackToWebReceiver() {
        assertEquals(Ssap.WEB_RECEIVER, Ssap.pickReceiver(points("netflix", Ssap.WEB_RECEIVER)))
    }

    @Test
    fun noReceiverInstalled() {
        assertNull(Ssap.pickReceiver(points("netflix")))
    }

    @Test
    fun hdmiInputIsRestorable() {
        assertTrue(Ssap.isRestorable("com.webos.app.hdmi4"))
    }

    @Test
    fun homeAndReceiversAreNotRestorable() {
        assertFalse(listOf(Ssap.HOME, Ssap.NATIVE_RECEIVER, Ssap.WEB_RECEIVER, null).any(Ssap::isRestorable))
    }
}

class DevicesTest {
    private val tv = Device(
        id = "uuid:4b1d2c3e-5f60-4a7b-8c9d-0e1f2a3b4c5d",
        kind = DeviceKind.LG_TV,
        name = "Living Room TV",
        model = "55TV0000XX",
        host = "192.168.0.120",
        location = "http://192.168.0.120:1881/",
        ssapKey = "k1",
    )

    @Test
    fun roundTripsTvWithKey() {
        assertEquals(tv, Devices.decode(Devices.encode(tv)))
    }

    @Test
    fun roundTripsSinkWithoutModelOrKey() {
        val sink = tv.copy(kind = DeviceKind.KASTIO_SINK, model = null, ssapKey = null)
        assertEquals(sink, Devices.decode(Devices.encode(sink)))
    }

    @Test
    fun badJsonDecodesToNull() {
        assertNull(Devices.decode("{\"id\":1}"))
    }

    @Test
    fun unknownKindDecodesToNull() {
        assertNull(Devices.decode(Devices.encode(tv).replace("LG_TV", "TOASTER")))
    }
}
