// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.util.Log
import java.net.Inet4Address
import java.net.InetAddress
import java.net.NetworkInterface
import java.net.SocketException

/**
 * The phone's IPv4 addresses on local networks a TV or a laptop can share
 * with it: the Wi-Fi it joined, and the networks it shares itself (hotspot,
 * USB or Bluetooth tethering).
 *
 * How Android lists a shared network varies: older versions do not list it
 * at all, newer ones list the hotspot as a Wi-Fi network whose routing table
 * holds only its own subnet, so multicast to it fails with ENETUNREACH. Both
 * are found here as interface addresses with a real subnet, and the devices
 * on them are reached by unicast and subnet broadcast, which need no route
 * beyond that subnet.
 */
object LocalNetworks {
    private const val TAG = "Kastio"

    /** One IPv4 address of an interface, with its subnet. */
    data class Address(val interfaceName: String, val address: Inet4Address, val prefix: Int)

    /** True when [peer] is in the subnet of [local]. */
    fun inSubnet(local: Address, peer: Inet4Address): Boolean {
        val mask = mask(local.prefix)
        return (toInt(local.address) and mask) == (toInt(peer) and mask)
    }

    /** The subnet's broadcast address, which reaches every device on it. */
    fun broadcast(local: Address): Inet4Address {
        val value = toInt(local.address) or mask(local.prefix).inv()
        val bytes = ByteArray(4) { i -> (value ushr (24 - 8 * i)).toByte() }
        return InetAddress.getByAddress(bytes) as Inet4Address
    }

    /** The address in [addresses] on the same subnet as [peer], the one [peer] can reach. */
    fun addressFacing(addresses: List<Address>, peer: Inet4Address): Address? =
        addresses.firstOrNull { inSubnet(it, peer) }

    /**
     * The addresses on local networks: a subnet with room for other devices.
     * A /31 or /32 is a point-to-point link such as mobile data.
     */
    fun lan(addresses: List<Address>): List<Address> = addresses.filter { it.prefix in 8..30 }

    /** A literal IPv4 address, or null; never a name lookup. */
    fun parseIpv4(host: String): Inet4Address? {
        val parts = host.split('.')
        if (parts.size != 4) return null
        val bytes = ByteArray(4)
        for ((i, part) in parts.withIndex()) {
            val value = part.toIntOrNull()?.takeIf { it in 0..255 && part.length in 1..3 } ?: return null
            bytes[i] = value.toByte()
        }
        return InetAddress.getByAddress(bytes) as Inet4Address
    }

    private fun mask(prefix: Int): Int = when (val p = prefix.coerceIn(0, 32)) {
        0 -> 0
        else -> -1 shl (32 - p)
    }

    private fun toInt(address: Inet4Address): Int =
        address.address.fold(0) { acc, b -> (acc shl 8) or (b.toInt() and 0xff) }

    /** Every IPv4 address on an interface that is up, loopback aside. */
    fun all(): List<Address> = try {
        NetworkInterface.getNetworkInterfaces()?.toList().orEmpty()
            .filter { it.isUp && !it.isLoopback }
            .flatMap { iface ->
                iface.interfaceAddresses.mapNotNull { a ->
                    (a.address as? Inet4Address)?.let { Address(iface.name, it, a.networkPrefixLength.toInt()) }
                }
            }
    } catch (e: SocketException) {
        Log.w(TAG, "cannot list the network interfaces: ${e.message}")
        emptyList()
    }

    /** The phone's addresses on local networks, logged for diagnosis. */
    fun lan(context: Context): List<Address> {
        val all = all()
        val lan = lan(all)
        val networks = networksByInterface(context).keys
        debugLog { "networks: interfaces ${all.joinToString { "${it.interfaceName}=${it.address.hostAddress}/${it.prefix}" }}; listed $networks; local ${lan.map { it.interfaceName }}" }
        return lan
    }

    /** Android's networks by interface name; a network the phone shares may be missing. */
    fun networksByInterface(context: Context): Map<String, Network> {
        val cm = context.getSystemService(ConnectivityManager::class.java)
        return cm.allNetworks.mapNotNull { network ->
            cm.getLinkProperties(network)?.interfaceName?.let { it to network }
        }.toMap()
    }

    /** The Wi-Fi network, so traffic does not leave over mobile data or a VPN. */
    fun wifiNetwork(context: Context): Network? {
        val cm = context.getSystemService(ConnectivityManager::class.java)
        return cm.allNetworks.firstOrNull { network ->
            cm.getNetworkCapabilities(network)?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true
        }
    }

    /**
     * The network to reach [host] over: the one on its subnet, none when its
     * subnet is on an interface Android does not list (the routing rules
     * reach it), and the Wi-Fi network for a host on no local subnet.
     */
    fun networkFor(context: Context, host: String): Network? {
        val peer = parseIpv4(host) ?: return wifiNetwork(context)
        val local = addressFacing(lan(all()), peer) ?: return wifiNetwork(context)
        return networksByInterface(context)[local.interfaceName]
    }

    /** The phone's address on the Wi-Fi network it joined. */
    private fun wifi(context: Context): Inet4Address? {
        val cm = context.getSystemService(ConnectivityManager::class.java)
        val network = wifiNetwork(context) ?: return null
        return cm.getLinkProperties(network)?.linkAddresses
            ?.map { it.address }
            ?.firstOrNull { it is Inet4Address && !it.isLoopbackAddress } as Inet4Address?
    }

    /**
     * The address [host] can reach this phone on: the one on its subnet, else
     * the Wi-Fi address, else any local network's.
     */
    fun addressFor(context: Context, host: String?): String? {
        val peer = host?.let(::parseIpv4)
        val facing = peer?.let { addressFacing(lan(all()), it) }?.address
        return (facing ?: wifi(context) ?: lan(all()).firstOrNull()?.address)?.hostAddress
    }
}
