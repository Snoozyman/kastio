// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SsdpTest {
    /** A reply as an LG webOS 22 TV sent it (55TV0000XX, recorded 2026-11-17). */
    private val lgReply = "HTTP/1.1 200 OK\r\n" +
        "Location: http://192.168.0.120:1881/\r\n" +
        "Cache-Control: max-age=1800\r\n" +
        "Server: WebOS/4.1.0 UPnP/1.0\r\n" +
        "EXT: \r\n" +
        "USN: uuid:4b1d2c3e-5f60-4a7b-8c9d-0e1f2a3b4c5d::urn:lge-com:service:webos-second-screen:1\r\n" +
        "ST: urn:lge-com:service:webos-second-screen:1\r\n" +
        "Date: Tue, 17 Nov 2026 09:40:27 GMT\r\n\r\n"

    @Test
    fun searchNamesTheServiceType() {
        val text = String(Ssdp.search(DeviceKind.LG_TV), Charsets.US_ASCII)
        assertTrue(text.contains("\r\nST: urn:lge-com:service:webos-second-screen:1\r\n"))
    }

    @Test
    fun searchEndsWithBlankLine() {
        assertTrue(String(Ssdp.search(DeviceKind.KASTIO_SINK), Charsets.US_ASCII).endsWith("\r\n\r\n"))
    }

    @Test
    fun parseReplyReadsLgTv() {
        assertEquals(
            SsdpReply("uuid:4b1d2c3e-5f60-4a7b-8c9d-0e1f2a3b4c5d", DeviceKind.LG_TV, "http://192.168.0.120:1881/"),
            Ssdp.parseReply(lgReply, "192.168.0.120"),
        )
    }

    @Test
    fun parseReplyAcceptsLowercaseHeaders() {
        val reply = "HTTP/1.1 200 OK\nst: urn:kastio-app:service:cast-sink:1\nusn: uuid:abc::x\nlocation: http://10.0.0.5:8080/\n\n"
        assertEquals(DeviceKind.KASTIO_SINK, Ssdp.parseReply(reply, "10.0.0.5")?.kind)
    }

    @Test
    fun parseReplyRejectsOtherServiceTypes() {
        val reply = lgReply.replace("lge-com:service:webos-second-screen:1", "schemas-upnp-org:device:MediaRenderer:1")
        assertNull(Ssdp.parseReply(reply, "192.168.0.120"))
    }

    @Test
    fun parseReplyRejectsLocationOnAnotherHost() {
        assertNull(Ssdp.parseReply(lgReply, "192.168.0.99"))
    }

    @Test
    fun parseReplyRejectsNotify() {
        assertNull(Ssdp.parseReply(lgReply.replace("HTTP/1.1 200 OK", "NOTIFY * HTTP/1.1"), "192.168.0.120"))
    }

    @Test
    fun parseReplyRejectsMissingUuid() {
        assertNull(Ssdp.parseReply(lgReply.replace("USN: uuid:", "USN: "), "192.168.0.120"))
    }

    @Test
    fun parseDescriptionReadsNameAndModel() {
        val xml = "<root><device><friendlyName>Living Room TV</friendlyName><manufacturer>LG Electronics</manufacturer>" +
            "<modelName>LG Smart TV</modelName><modelNumber>55TV0000XX</modelNumber></device></root>"
        assertEquals(Ssdp.Description("Living Room TV", "55TV0000XX"), Ssdp.parseDescription(xml))
    }

    @Test
    fun parseDescriptionUnescapesEntities() {
        assertEquals("Tom & Ann's TV", Ssdp.parseDescription("<friendlyName>Tom &amp; Ann&apos;s TV</friendlyName>")?.name)
    }

    @Test
    fun parseDescriptionFallsBackToModelName() {
        assertEquals("Desk", Ssdp.parseDescription("<friendlyName>PC</friendlyName><modelName>Desk</modelName>")?.model)
    }

    @Test
    fun parseDescriptionRejectsMissingName() {
        assertNull(Ssdp.parseDescription("<root><modelName>x</modelName></root>"))
    }
}
