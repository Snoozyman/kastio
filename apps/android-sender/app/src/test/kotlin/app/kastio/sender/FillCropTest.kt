// SPDX-License-Identifier: GPL-3.0-or-later
package app.kastio.sender

import org.junit.Assert.assertEquals
import org.junit.Test

class FillCropTest {
    @Test
    fun pixel10aCropsSidesOneToOne() {
        // 1080 x 2424 panel, 1920 x 1080 output: capture 2424 wide, keep the middle 1920.
        assertEquals(FillCrop.Plan(2424, 1080, 252, 0), FillCrop.plan(1080, 2424, 1920, 1080))
    }

    @Test
    fun orientationOfPanelDoesNotMatter() {
        assertEquals(FillCrop.plan(1080, 2400, 1920, 1080), FillCrop.plan(2400, 1080, 1920, 1080))
    }

    @Test
    fun sixteenByNinePanelNeedsNoCrop() {
        assertEquals(FillCrop.Plan(1920, 1080, 0, 0), FillCrop.plan(1080, 1920, 1920, 1080))
    }

    @Test
    fun tabletCropsTopAndBottom() {
        // 16:10 panel: capture 1920 x 1200, keep rows 60 to 1140.
        assertEquals(FillCrop.Plan(1920, 1200, 0, 60), FillCrop.plan(1600, 2560, 1920, 1080))
    }

    @Test
    fun keptRegionIsOutputSize() {
        val plan = FillCrop.plan(1440, 3120, 1280, 720)
        assertEquals(1280 to 720, (plan.right(1280) - plan.left) to (plan.bottom(720) - plan.top))
    }
}
