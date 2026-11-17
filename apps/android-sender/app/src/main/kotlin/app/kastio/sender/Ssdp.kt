// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import java.net.URI

/** What a discovered device is, which decides how the phone launches its receiver. */
enum class DeviceKind(val searchTarget: String) {
    /** An LG webOS TV, found through its own second-screen service and launched over SSAP. */
    LG_TV("urn:lge-com:service:webos-second-screen:1"),

    /** A Kastio sink that announces itself, such as `kastio-test-sink --discoverable`. */
    KASTIO_SINK("urn:kastio-app:service:cast-sink:1"),
    ;

    companion object {
        fun of(searchTarget: String): DeviceKind? = entries.firstOrNull { it.searchTarget == searchTarget }
    }
}

/** A device found on the local network. [id] stays the same when the device's address changes. */
data class Device(
    val id: String,
    val kind: DeviceKind,
    val name: String,
    val model: String?,
    val host: String,
    val location: String,
    /** The key an LG TV handed out when the user allowed this phone over SSAP. */
    val ssapKey: String? = null,
)

/** One SSDP search reply, before its description has been fetched. */
data class SsdpReply(val id: String, val kind: DeviceKind, val location: String)

/** SSDP (UPnP discovery) messages, kept free of I/O so they can be unit-tested. */
object Ssdp {
    const val ADDRESS = "239.255.255.250"
    const val PORT = 1900

    /** How long devices may wait before answering, in seconds. */
    private const val MX = 1

    /** Upper bound for a description document; LG's is about 2 KB. */
    const val MAX_DESCRIPTION_BYTES = 64 * 1024

    fun search(kind: DeviceKind): ByteArray =
        (
            "M-SEARCH * HTTP/1.1\r\n" +
                "HOST: $ADDRESS:$PORT\r\n" +
                "MAN: \"ssdp:discover\"\r\n" +
                "MX: $MX\r\n" +
                "ST: ${kind.searchTarget}\r\n\r\n"
            ).toByteArray(Charsets.US_ASCII)

    /**
     * Reads a search reply sent from [sourceHost]. Returns null for anything
     * that is not a reply for a kind we search for, and for replies whose
     * description lives on another host than the one that answered.
     */
    fun parseReply(packet: String, sourceHost: String): SsdpReply? {
        val lines = packet.split("\r\n", "\n")
        if (!lines.first().trim().startsWith("HTTP/1.1 200", ignoreCase = true)) return null
        val headers = lines.drop(1).mapNotNull { line ->
            val colon = line.indexOf(':')
            if (colon <= 0) null else line.substring(0, colon).trim().lowercase() to line.substring(colon + 1).trim()
        }.toMap()
        val kind = DeviceKind.of(headers["st"] ?: return null) ?: return null
        val id = headers["usn"]?.substringBefore("::")?.takeIf { it.startsWith("uuid:") } ?: return null
        val location = headers["location"] ?: return null
        val uri = runCatching { URI(location) }.getOrNull() ?: return null
        if (uri.scheme != "http" || uri.host != sourceHost) return null
        return SsdpReply(id, kind, location)
    }

    /** Fields read from a UPnP device description. */
    data class Description(val name: String, val model: String?)

    /**
     * Reads the first `friendlyName` and `modelNumber` (or `modelName`) from a
     * description. A full XML parser is not needed for three flat elements, and
     * avoiding one keeps entity expansion out of reach of other devices on the
     * network.
     */
    fun parseDescription(xml: String): Description? {
        val name = element(xml, "friendlyName")?.takeIf { it.isNotBlank() } ?: return null
        val model = element(xml, "modelNumber") ?: element(xml, "modelName")
        return Description(name.take(MAX_NAME), model?.take(MAX_NAME))
    }

    private const val MAX_NAME = 64

    private fun element(xml: String, tag: String): String? {
        val open = xml.indexOf("<$tag>").takeIf { it >= 0 } ?: return null
        val start = open + tag.length + 2
        val end = xml.indexOf("</$tag>", start).takeIf { it >= 0 } ?: return null
        return unescape(xml.substring(start, end).trim())
    }

    private fun unescape(text: String): String = text
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}
