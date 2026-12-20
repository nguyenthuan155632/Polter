package dev.polter.viewer

import dev.polter.viewer.JobAlerts.Decision
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class JobAlertsTest {
    private fun decide(
        visible: Boolean = false,
        hiddenForMs: Long = 60_000L,
        sessionLive: Boolean = true,
        allowed: Boolean = true,
        text: String = "The job may be done.",
    ) = JobAlerts.decide(text, visible, hiddenForMs, sessionLive, allowed)

    @Test
    fun aJobThatFinishesWhileTheAppIsAwayIsPosted() {
        assertEquals(Decision.POST, decide())
    }

    @Test
    fun nothingIsPostedWhileTheAppIsOnScreen() {
        assertEquals(Decision.VISIBLE, decide(visible = true, hiddenForMs = 0))
    }

    @Test
    fun aJobDoneJustAfterTheAppWentAwayIsTheChangeOfVisibilityNotAJob() {
        assertEquals(Decision.JUST_HIDDEN, decide(hiddenForMs = 0))
        assertEquals(Decision.JUST_HIDDEN, decide(hiddenForMs = JobAlerts.SETTLE_AFTER_HIDDEN_MS - 1))
        assertEquals(Decision.POST, decide(hiddenForMs = JobAlerts.SETTLE_AFTER_HIDDEN_MS))
    }

    @Test
    fun withoutASessionOrPermissionOrTextNothingIsPosted() {
        assertEquals(Decision.NO_SESSION, decide(sessionLive = false))
        assertEquals(Decision.NOTIFICATIONS_OFF, decide(allowed = false))
        assertEquals(Decision.EMPTY, decide(text = "  "))
    }

    @Test
    fun theViewersFiguresAreWrittenPlainly() {
        assertEquals("busy 41 s over 63 s then quiet 10 s", JobAlerts.describe(41, 63, 10))
        assertEquals("no figures (an older viewer)", JobAlerts.describe(null, null, null))
    }

    @Test
    fun ticksAreSummedUpNowAndThen() {
        val ticks = BackgroundTicks(reportEvery = 3)
        ticks.start(0)
        var lines = (1..6).map { second ->
            ticks.answer(second * 1000L - 500)
            ticks.sentOne(second * 1000L)
        }
        assertEquals(listOf(null, null, "in the background 3 s: 3 ticks, 3 answered", null, null, "in the background 6 s: 6 ticks, 6 answered"), lines)
        assertEquals(6, ticks.sent)
        lines = (7..9).map { ticks.sentOne(it * 1000L) }
        assertTrue(lines.filterNotNull().isNotEmpty())
    }

    @Test
    fun aViewerThatNeverAnswersIsReportedOnce() {
        val ticks = BackgroundTicks(reportEvery = 1000, silentAfterMs = 5_000L)
        ticks.start(0)
        val lines = (1..20).mapNotNull { ticks.sentOne(it * 1000L) }
        assertEquals(1, lines.size)
        assertTrue(lines[0].contains("does not answer"))
    }

    @Test
    fun aViewerThatStopsAnsweringIsReportedOnceUntilItAnswersAgain() {
        val ticks = BackgroundTicks(reportEvery = 1000, silentAfterMs = 5_000L)
        ticks.start(0)
        for (second in 1..10) {
            ticks.answer(second * 1000L - 100)
            assertNull(ticks.sentOne(second * 1000L))
        }
        val quiet = (11..30).mapNotNull { ticks.sentOne(it * 1000L) }
        assertEquals(1, quiet.size)
        assertTrue(quiet[0].contains("stopped answering"))
        ticks.answer(31_000L)
        assertNull(ticks.sentOne(31_500L))
    }
}
