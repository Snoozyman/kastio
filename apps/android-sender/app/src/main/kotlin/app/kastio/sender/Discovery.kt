// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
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
     * Where a search goes out: the Wi-Fi network the phone joined, or a
     * network it shares (hotspot, USB or Bluetooth tethering), which Android
     * does not list as a [Network].
     */
    private sealed interface Path {
        /** The network to fetch descriptions over; null follows the routing rules. */
        val network: Network?

        data class Joined(override val network: Network?) : Path
        data class Shared(val local: LocalNetworks.Address) : Path {
            override val network: Network? get() = null
        }
    }

    private fun paths(context: Context): List<Path> {
        val wifi = wifiNetwork(context)?.let { Path.Joined(it) }
        val shared = LocalNetworks.shared(context).map { Path.Shared(it) }
        // With neither, search the default network as before.
        return listOfNotNull(wifi).plus(shared).ifEmpty { listOf(Path.Joined(null)) }
    }

    private fun open(path: Path): DatagramSocket = when (path) {
        is Path.Joined -> DatagramSocket().also { socket -> path.network?.bindSocket(socket) }
        is Path.Shared -> MulticastSocket(InetSocketAddress(path.local.address, 0)).also { socket ->
            // Without this the search follows the default route, out over mobile data.
            NetworkInterface.getByName(path.local.interfaceName)?.let { socket.networkInterface = it }
        }
    }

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
                    Log.i(TAG, "discovery: cannot search on $path: ${e.message}")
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
            Log.i(TAG, "discovery: searching on $path from ${socket.localSocketAddress}")
            val group = InetAddress.getByName(Ssdp.ADDRESS)
            val buffer = ByteArray(2048)
            val started = TimeSource.Monotonic.markNow()
            var nextSearch = started
            while (started.elapsedNow() < duration) {
                ensureActive()
                if (nextSearch.hasPassedNow()) {
                    for (kind in DeviceKind.entries) {
                        val message = Ssdp.search(kind)
                        socket.send(DatagramPacket(message, message.size, group, Ssdp.PORT))
                    }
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
                    Log.i(TAG, "discovery: ignored a reply from $host: ${text.lineSequence().firstOrNull()}")
                    continue
                }
                if (!seen.add(reply.id)) continue
                Log.i(TAG, "discovery: ${reply.kind} at $host on $path")
                found(reply, host)
            }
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

    /**
     * The network to reach the device at [host] over: none for a device on a
     * network the phone shares (the routing rules reach it, and binding to
     * Wi-Fi would not), else the Wi-Fi network.
     */
    fun networkFor(context: Context, host: String): Network? =
        if (LocalNetworks.isOnShared(context, host)) null else wifiNetwork(context)

    /** The Wi-Fi network, so traffic does not leave over mobile data or a VPN. */
    private fun wifiNetwork(context: Context): Network? {
        val cm = context.getSystemService(ConnectivityManager::class.java)
        return cm.allNetworks.firstOrNull { network ->
            cm.getNetworkCapabilities(network)?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true
        }
    }
}
