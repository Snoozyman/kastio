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

    // As a phone sharing its hotspot listed them (Android lists wlan1 as Wi-Fi).
    private val hotspot = address("wlan1", "10.35.61.195", 24)
    private val mobile = address("rmnet16", "10.22.28.117", 32)
    private val wifi = address("wlan0", "192.168.1.20", 24)

    @Test
    fun inSubnetMatchesOnlyTheSamePrefix() {
        assertTrue(LocalNetworks.inSubnet(hotspot, ip("10.35.61.75")))
        assertFalse(LocalNetworks.inSubnet(hotspot, ip("10.35.62.75")))
        assertTrue(LocalNetworks.inSubnet(address("x", "172.16.5.1", 12), ip("172.31.0.1")))
    }

    @Test
    fun addressFacingPicksTheHotspotForALaptopOnIt() {
        val all = listOf(mobile, wifi, hotspot)
        assertEquals(hotspot, LocalNetworks.addressFacing(all, ip("10.35.61.75")))
        assertEquals(wifi, LocalNetworks.addressFacing(all, ip("192.168.1.120")))
        assertNull(LocalNetworks.addressFacing(LocalNetworks.lan(all), ip("10.22.28.118")))
    }

    @Test
    fun lanLeavesOutMobileData() {
        assertEquals(listOf(wifi, hotspot), LocalNetworks.lan(listOf(mobile, wifi, hotspot)))
    }

    @Test
    fun broadcastIsTheTopOfTheSubnet() {
        assertEquals("10.35.61.255", LocalNetworks.broadcast(hotspot).hostAddress)
        assertEquals("172.31.255.255", LocalNetworks.broadcast(address("x", "172.16.5.1", 12)).hostAddress)
        assertEquals("192.168.43.3", LocalNetworks.broadcast(address("x", "192.168.43.1", 30)).hostAddress)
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
