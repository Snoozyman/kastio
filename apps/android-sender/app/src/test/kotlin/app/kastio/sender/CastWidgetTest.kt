// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import org.junit.Assert.assertEquals
import org.junit.Test

class CastWidgetTest {
    @Test
    fun idleWithDeviceOffersCast() {
        assertEquals(R.string.widget_ready to CastWidget.Button.CAST, CastWidget.look(CastState.IDLE, hasDevice = true))
    }

    @Test
    fun idleWithoutDeviceOffersChoose() {
        assertEquals(CastWidget.Button.CHOOSE, CastWidget.look(CastState.IDLE, hasDevice = false).second)
    }

    @Test
    fun connectingOffersStop() {
        assertEquals(R.string.widget_connecting to CastWidget.Button.STOP, CastWidget.look(CastState.WAITING, true))
    }

    @Test
    fun castingOffersStop() {
        assertEquals(R.string.widget_casting to CastWidget.Button.STOP, CastWidget.look(CastState.STREAMING, true))
    }
}
