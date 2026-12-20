package dev.polter.viewer

import java.net.URI

/**
 * A computer the app has opened: its link as given (with the token, if any), and the name the
 * user gave it, if any.
 */
data class SavedHost(val url: String, val name: String? = null) {
    /** What tells computers apart: scheme, name and port. A new token is the same computer. */
    val key: String = keyOf(url)

    /** The computer's address, with its port when it has one. */
    val address: String = runCatching { URI(url) }.getOrNull()?.let { uri ->
        val host = uri.host ?: return@let null
        if (uri.port >= 0) "$host:${uri.port}" else host
    } ?: url

    /** The name shown in the list: the user's, else the address. */
    val label: String = name ?: address

    companion object {
        fun keyOf(url: String): String = runCatching { URI(url) }.getOrNull()?.let { uri ->
            val scheme = uri.scheme?.lowercase() ?: return@let null
            val host = uri.host?.lowercase() ?: return@let null
            val port = when {
                uri.port >= 0 -> uri.port
                scheme == "http" -> 80
                else -> 443
            }
            "$scheme://$host:$port"
        } ?: url
    }
}

/**
 * The computers opened before, latest first, kept as one link per line. Opening one again
 * moves it to the front and keeps its newest link; at most [LIMIT] are remembered.
 */
object SavedHosts {
    const val LIMIT = 8

    const val NAME_LIMIT = 40

    /** One computer per line: the link, then a tab and the name when it has one. */
    fun parse(stored: String?): List<SavedHost> =
        stored.orEmpty().lines().mapNotNull { line ->
            val url = line.substringBefore('\t').trim()
            if (url.isEmpty()) null else SavedHost(url, cleanName(line.substringAfter('\t', "")))
        }.distinctBy { it.key }.take(LIMIT)

    fun store(hosts: List<SavedHost>): String =
        hosts.joinToString("\n") { if (it.name == null) it.url else it.url + "\t" + it.name }

    /** Opened again, a computer keeps the name it was given. */
    fun opened(hosts: List<SavedHost>, url: String): List<SavedHost> {
        val key = SavedHost.keyOf(url)
        val latest = SavedHost(url, hosts.firstOrNull { it.key == key }?.name)
        return (listOf(latest) + hosts.filter { it.key != key }).take(LIMIT)
    }

    /** Gives the computer `name`; an empty one brings its address back. */
    fun renamed(hosts: List<SavedHost>, key: String, name: String?): List<SavedHost> =
        hosts.map { if (it.key == key) it.copy(name = cleanName(name)) else it }

    /** One line of at most [NAME_LIMIT] characters, or null when nothing is left. */
    fun cleanName(text: String?): String? =
        text.orEmpty().replace(Regex("\\s+"), " ").trim().take(NAME_LIMIT).trim().ifEmpty { null }

    fun without(hosts: List<SavedHost>, key: String): List<SavedHost> = hosts.filter { it.key != key }
}
