// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.content.Context
import android.net.Network
import android.util.Log
import java.io.ByteArrayOutputStream
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.HttpURLConnection
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.MulticastSocket
import java.net.NetworkInterface
import java.net.SocketTimeoutException
import java.net.URL
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlin.time.TimeSource
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.channelFlow
import kotlinx.coroutines.flow.firstOrNull
import kotlinx.coroutines.flow.flowOn
import kotlinx.coroutines.launch

/**
 * Finds cast targets on the Wi-Fi network with SSDP: LG TVs through their
 * built-in second-screen service, and Kastio sinks that announce themselves.
 * Each device is emitted once, after its description has been read.
 */
object Discovery {
    private const val TAG = "Kastio"

    /** A search is repeated this often; one lost UDP packet must not hide a TV. */
    private val RESEND = 1.seconds
    private const val RECEIVE_TIMEOUT_MS = 250
    private const val HTTP_TIMEOUT_MS = 2000

    /**
     * Where a search goes out: one of the phone's local networks, Wi-Fi it
     * joined or one it shares (hotspot, USB or Bluetooth tethering).
     * [network] is Android's network for it, null when Android does not list it.
     */
    private data class Path(val local: LocalNetworks.Address?, val network: Network?) {
        override fun toString() = local?.let { "${it.interfaceName} ${it.address.hostAddress}/${it.prefix}" } ?: "the default network"
    }

    private fun paths(context: Context): List<Path> {
        val networks = LocalNetworks.networksByInterface(context)
        val lan = LocalNetworks.lan(context).map { Path(it, networks[it.interfaceName]) }
        // With no local network, search Wi-Fi (or the default network) as before.
        return lan.ifEmpty { listOf(Path(null, LocalNetworks.wifiNetwork(context))) }
    }

    private fun open(path: Path): MulticastSocket {
        val bind = path.local?.let { InetSocketAddress(it.address, 0) } ?: InetSocketAddress(0)
        return MulticastSocket(bind).also { socket ->
            socket.broadcast = true
            path.network?.bindSocket(socket)
            // Without this a multicast search follows the default route, out over mobile data.
            path.local?.let { NetworkInterface.getByName(it.interfaceName) }?.let { socket.networkInterface = it }
        }
    }

    /**
     * Where a search is sent: the SSDP group, and on a local network also its
     * broadcast address. A hotspot's routing table can lack a route for the
     * group (ENETUNREACH); broadcast needs none, and SSDP listeners bound to
     * every address on port 1900 receive it.
     */
    private fun targets(path: Path): List<InetAddress> =
        listOfNotNull(InetAddress.getByName(Ssdp.ADDRESS), path.local?.let(LocalNetworks::broadcast))

    fun scan(context: Context, duration: Duration = 3.seconds): Flow<Device> = channelFlow {
        val seen = java.util.Collections.synchronizedSet(mutableSetOf<String>())
        for (path in paths(context)) {
            launch {
                try {
                    search(path, duration, seen) { reply, host ->
                        launch { describe(path.network, reply, host)?.let { send(it) } }
                    }
                } catch (e: java.io.IOException) {
                    // One network failing (no route, interface gone) must not end the others.
                    Log.w(TAG, "discovery: cannot search on $path: ${e.message}")
                }
            }
        }
    }.flowOn(Dispatchers.IO)

    /** Searches on one network for [duration], calling [found] once per device. */
    private suspend fun search(
        path: Path,
        duration: Duration,
        seen: MutableSet<String>,
        found: (SsdpReply, String) -> Unit,
    ) = coroutineScope {
        open(path).use { socket ->
            socket.soTimeout = RECEIVE_TIMEOUT_MS
            debugLog { "discovery: searching on $path from ${socket.localSocketAddress}" }
            // A target that fails once (no route) is dropped; the path fails only when all do.
            val targets = targets(path).toMutableList()
            val buffer = ByteArray(2048)
            val started = TimeSource.Monotonic.markNow()
            var nextSearch = started
            while (started.elapsedNow() < duration) {
                ensureActive()
                if (nextSearch.hasPassedNow()) {
                    val failed = sendSearches(socket, targets)
                    for ((target, error) in failed) {
                        debugLog { "discovery: cannot send to ${target.hostAddress} on $path: ${error.message}" }
                        targets.remove(target)
                    }
                    if (targets.isEmpty()) throw failed.last().second
                    nextSearch += RESEND
                }
                val packet = DatagramPacket(buffer, buffer.size)
                try {
                    socket.receive(packet)
                } catch (_: SocketTimeoutException) {
                    continue
                }
                val host = packet.address.hostAddress ?: continue
                val text = String(packet.data, packet.offset, packet.length, Charsets.UTF_8)
                val reply = Ssdp.parseReply(text, host)
                if (reply == null) {
                    debugLog { "discovery: ignored a reply from $host: ${text.lineSequence().firstOrNull()}" }
                    continue
                }
                if (!seen.add(reply.id)) continue
                debugLog { "discovery: ${reply.kind} at $host on $path" }
                found(reply, host)
            }
        }
    }

    /** Sends one search per device kind to each target; returns the targets that failed. */
    private fun sendSearches(socket: DatagramSocket, targets: List<InetAddress>): List<Pair<InetAddress, java.io.IOException>> =
        targets.mapNotNull { target ->
            try {
                for (kind in DeviceKind.entries) {
                    val message = Ssdp.search(kind)
                    socket.send(DatagramPacket(message, message.size, target, Ssdp.PORT))
                }
                null
            } catch (e: java.io.IOException) {
                target to e
            }
        }

    /** Looks for one device by id, so a saved device's current address is used. */
    suspend fun find(context: Context, id: String, timeout: Duration = 4.seconds): Device? =
        scan(context, timeout).firstOrNull { it.id == id }

    /** Reads the device's name and model; null if it does not answer properly. */
    private fun describe(network: Network?, reply: SsdpReply, host: String): Device? {
        val xml = try {
            fetch(network, URL(reply.location))
        } catch (e: java.io.IOException) {
            Log.i(TAG, "discovery: no description from $host: ${e.message}")
            null
        } ?: return null
        val description = Ssdp.parseDescription(xml) ?: return null
        return Device(reply.id, reply.kind, description.name, description.model, host, reply.location)
    }

    private fun fetch(network: Network?, url: URL): String? {
        val connection = open(network, url)
        try {
            if (connection.responseCode != HttpURLConnection.HTTP_OK) return null
            return connection.inputStream.use { readLimited(it, Ssdp.MAX_DESCRIPTION_BYTES) }
        } finally {
            connection.disconnect()
        }
    }

    private fun readLimited(input: java.io.InputStream, limit: Int): String? {
        val out = ByteArrayOutputStream()
        val chunk = ByteArray(4096)
        while (true) {
            val n = input.read(chunk)
            if (n < 0) break
            if (out.size() + n > limit) return null
            out.write(chunk, 0, n)
        }
        return out.toString(Charsets.UTF_8.name())
    }

    /** An HTTP connection to a device on the local network. */
    fun open(network: Network?, url: URL): HttpURLConnection {
        val connection = (network?.openConnection(url) ?: url.openConnection()) as HttpURLConnection
        connection.connectTimeout = HTTP_TIMEOUT_MS
        connection.readTimeout = HTTP_TIMEOUT_MS
        connection.instanceFollowRedirects = false
        return connection
    }

    /** The network to reach the device at [host] over; see [LocalNetworks.networkFor]. */
    fun networkFor(context: Context, host: String): Network? = LocalNetworks.networkFor(context, host)
}

/** The log tag; `adb logcat -s Kastio` shows the app's lines. */
internal const val LOG_TAG = "Kastio"

/**
 * Logs a detail line only when debug logging is on for the tag, which
 * `adb shell setprop log.tag.Kastio DEBUG` does (off by default). The message
 * is built only then.
 */
internal inline fun debugLog(message: () -> String) {
    if (Log.isLoggable(LOG_TAG, Log.DEBUG)) Log.d(LOG_TAG, message())
}
