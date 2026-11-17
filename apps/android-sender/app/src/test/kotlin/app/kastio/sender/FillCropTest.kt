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

class DesktopFrameTest {
    @Test
    fun pixelLandscapeFillsWidth() {
        // 2424 x 1080 scaled to 1920 wide is 855 high, rounded down to 848.
        assertEquals(1920 to 848, FillCrop.desktopFrame(1080, 2424, landscape = true, 1920, 1080))
    }

    @Test
    fun pixelPortraitFillsHeight() {
        assertEquals(480 to 1072, FillCrop.desktopFrame(1080, 2424, landscape = false, 1920, 1080))
    }

    @Test
    fun sixteenByNineLandscapeKeepsBox() {
        assertEquals(1920 to 1072, FillCrop.desktopFrame(1080, 1920, landscape = true, 1920, 1080))
    }

    @Test
    fun staysInsideSmallerBox() {
        val (w, h) = FillCrop.desktopFrame(1080, 2424, landscape = true, 1280, 720)
        assertEquals(true, w <= 1280 && h <= 720 && w % 16 == 0 && h % 16 == 0)
    }
}
