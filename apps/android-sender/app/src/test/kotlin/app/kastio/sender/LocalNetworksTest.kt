// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import java.net.Inet4Address
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class LocalNetworksTest {
    private fun ip(text: String): Inet4Address = requireNotNull(LocalNetworks.parseIpv4(text))
    private fun address(name: String, text: String, prefix: Int) = LocalNetworks.Address(name, ip(text), prefix)

    private val wifi = address("wlan0", "192.168.1.20", 24)
    private val hotspot = address("ap0", "10.180.42.1", 24)
    private val mobile = address("rmnet_data0", "100.71.3.9", 30)

    @Test
    fun inSubnetMatchesOnlyTheSamePrefix() {
        assertTrue(LocalNetworks.inSubnet(hotspot, ip("10.180.42.77")))
        assertFalse(LocalNetworks.inSubnet(hotspot, ip("10.180.43.77")))
        assertTrue(LocalNetworks.inSubnet(address("x", "172.16.5.1", 12), ip("172.31.0.1")))
    }

    @Test
    fun addressFacingPicksTheHotspotForALaptopOnIt() {
        val all = listOf(mobile, wifi, hotspot)
        assertEquals(hotspot, LocalNetworks.addressFacing(all, ip("10.180.42.150")))
        assertEquals(wifi, LocalNetworks.addressFacing(all, ip("192.168.1.120")))
        assertNull(LocalNetworks.addressFacing(all, ip("8.8.8.8")))
    }

    @Test
    fun sharedLeavesOutTheNetworksThePhoneJoined() {
        val shared = LocalNetworks.shared(listOf(mobile, wifi, hotspot), setOf("wlan0", "rmnet_data0"))
        assertEquals(listOf(hotspot), shared)
    }

    @Test
    fun parseIpv4TakesOnlyLiteralAddresses() {
        assertEquals("192.168.1.120", LocalNetworks.parseIpv4("192.168.1.120")?.hostAddress)
        assertNull(LocalNetworks.parseIpv4("tv.local"))
        assertNull(LocalNetworks.parseIpv4("256.1.1.1"))
        assertNull(LocalNetworks.parseIpv4("1.2.3"))
        assertNull(LocalNetworks.parseIpv4("1.2.3.4.5"))
        assertNull(LocalNetworks.parseIpv4("1.2.3.-4"))
    }
}
