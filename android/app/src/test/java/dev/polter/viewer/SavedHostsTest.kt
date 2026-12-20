package dev.polter.viewer

import org.junit.Assert.assertEquals
import org.junit.Test

class SavedHostsTest {
    @Test
    fun aComputerIsToldByItsAddressNotItsToken() {
        val first = SavedHost("http://192.168.1.20:7444/?token=aaa")
        val again = SavedHost("http://192.168.1.20:7444/?token=bbb")
        assertEquals(first.key, again.key)
        assertEquals("192.168.1.20:7444", first.label)
        assertEquals("mac.tailnet.ts.net", SavedHost("https://Mac.tailnet.ts.net/").label.lowercase())
        assertEquals(SavedHost("https://mac.tailnet.ts.net").key, SavedHost("https://MAC.tailnet.ts.net:443/x").key)
    }

    @Test
    fun openingAComputerPutsItFirstWithItsNewestLink() {
        var hosts = SavedHosts.opened(emptyList(), "https://mac.ts.net/")
        hosts = SavedHosts.opened(hosts, "http://10.0.0.5:7444/?token=old")
        hosts = SavedHosts.opened(hosts, "https://mac.ts.net/")
        hosts = SavedHosts.opened(hosts, "http://10.0.0.5:7444/?token=new")
        assertEquals(listOf("http://10.0.0.5:7444/?token=new", "https://mac.ts.net/"), hosts.map { it.url })
    }

    @Test
    fun theListSurvivesStoringAndStaysBounded() {
        var hosts = emptyList<SavedHost>()
        for (n in 1..12) hosts = SavedHosts.opened(hosts, "https://pc$n.ts.net/")
        assertEquals(SavedHosts.LIMIT, hosts.size)
        assertEquals("https://pc12.ts.net/", hosts.first().url)
        assertEquals(hosts, SavedHosts.parse(SavedHosts.store(hosts)))
        assertEquals(emptyList<SavedHost>(), SavedHosts.parse(null))
        assertEquals(1, SavedHosts.parse("https://a.ts.net/\n\nhttps://a.ts.net/?token=x\n").size)
    }

    @Test
    fun aComputerCanBeForgotten() {
        val hosts = SavedHosts.opened(SavedHosts.opened(emptyList(), "https://a.ts.net/"), "https://b.ts.net/")
        assertEquals(listOf("https://b.ts.net/"), SavedHosts.without(hosts, SavedHost("https://a.ts.net/x").key).map { it.url })
    }

    @Test
    fun aGivenNameStaysThroughNewLinksAndStoring() {
        var hosts = SavedHosts.opened(emptyList(), "http://10.0.0.5:7444/?token=old")
        hosts = SavedHosts.renamed(hosts, hosts[0].key, "  Work\tUbuntu \n ")
        assertEquals("Work Ubuntu", hosts[0].label)
        hosts = SavedHosts.opened(hosts, "http://10.0.0.5:7444/?token=new")
        assertEquals(listOf(SavedHost("http://10.0.0.5:7444/?token=new", "Work Ubuntu")), hosts)
        assertEquals(hosts, SavedHosts.parse(SavedHosts.store(hosts)))
        // An empty name brings the address back.
        hosts = SavedHosts.renamed(hosts, hosts[0].key, "   ")
        assertEquals("10.0.0.5:7444", hosts[0].label)
        assertEquals(SavedHosts.NAME_LIMIT, SavedHosts.cleanName("x".repeat(100))!!.length)
    }
}
