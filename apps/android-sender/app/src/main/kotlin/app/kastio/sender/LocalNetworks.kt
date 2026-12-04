// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.util.Log
import java.net.Inet4Address
import java.net.InetAddress
import java.net.NetworkInterface
import java.net.SocketException

/**
 * The phone's IPv4 addresses on the networks a TV or a laptop can share with
 * it: the Wi-Fi it joined, and the networks it shares itself (hotspot, USB or
 * Bluetooth tethering).
 *
 * Android lists only the networks the phone joined. A shared network is an
 * interface that belongs to none of them. Apps reach the devices on it
 * without binding to a network: netd routes traffic for directly connected
 * tethering subnets ahead of the default network (the `local_network` table,
 * RULE_PRIORITY_LOCAL_NETWORK in system/netd RouteController.h).
 */
object LocalNetworks {
    private const val TAG = "Kastio"

    /** One IPv4 address of an interface, with its subnet. */
    data class Address(val interfaceName: String, val address: Inet4Address, val prefix: Int)

    /** True when [peer] is in the subnet of [local]. */
    fun inSubnet(local: Address, peer: Inet4Address): Boolean {
        val prefix = local.prefix.coerceIn(0, 32)
        if (prefix == 0) return true
        val mask = (-1 shl (32 - prefix))
        return (toInt(local.address) and mask) == (toInt(peer) and mask)
    }

    /** The address in [addresses] on the same subnet as [peer], the one [peer] can reach. */
    fun addressFacing(addresses: List<Address>, peer: Inet4Address): Address? =
        addresses.firstOrNull { inSubnet(it, peer) }

    /** The addresses on interfaces that belong to no network the phone joined. */
    fun shared(addresses: List<Address>, joinedInterfaces: Set<String>): List<Address> =
        addresses.filter { it.interfaceName !in joinedInterfaces }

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

    /** The interfaces of the networks the phone joined: Wi-Fi, mobile data, VPN. */
    private fun joinedInterfaces(context: Context): Set<String> {
        val cm = context.getSystemService(ConnectivityManager::class.java)
        return cm.allNetworks.mapNotNull { cm.getLinkProperties(it)?.interfaceName }.toSet()
    }

    /** The phone's addresses on the networks it shares (hotspot, USB or Bluetooth tethering). */
    fun shared(context: Context): List<Address> {
        val all = all()
        val joined = joinedInterfaces(context)
        val shared = shared(all, joined)
        Log.i(TAG, "networks: interfaces ${all.joinToString { "${it.interfaceName}=${it.address.hostAddress}/${it.prefix}" }}; joined $joined; shared ${shared.map { it.interfaceName }}")
        return shared
    }

    /** The phone's address on the Wi-Fi network it joined. */
    fun wifi(context: Context): Inet4Address? {
        val cm = context.getSystemService(ConnectivityManager::class.java)
        val network = cm.allNetworks.firstOrNull {
            cm.getNetworkCapabilities(it)?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true
        } ?: return null
        return cm.getLinkProperties(network)?.linkAddresses
            ?.map { it.address }
            ?.firstOrNull { it is Inet4Address && !it.isLoopbackAddress } as Inet4Address?
    }

    /** True when [host] is on a network the phone shares rather than joined. */
    fun isOnShared(context: Context, host: String): Boolean {
        val peer = parseIpv4(host) ?: return false
        return addressFacing(shared(context), peer) != null
    }

    /**
     * The address [host] can reach this phone on: the one on its subnet, else
     * the Wi-Fi address, else a shared network's.
     */
    fun addressFor(context: Context, host: String?): String? {
        val peer = host?.let(::parseIpv4)
        val facing = peer?.let { addressFacing(all(), it) }?.address
        return (facing ?: wifi(context) ?: shared(context).firstOrNull()?.address)?.hostAddress
    }
}
