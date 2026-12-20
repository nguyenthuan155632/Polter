package dev.polter.viewer

import java.net.URI

/** A computer the app has opened: its link as given (with the token, if any). */
data class SavedHost(val url: String) {
    /** What tells computers apart: scheme, name and port. A new token is the same computer. */
    val key: String = keyOf(url)

    /** The name shown in the list: the computer's address, with its port when it has one. */
    val label: String = runCatching { URI(url) }.getOrNull()?.let { uri ->
        val host = uri.host ?: return@let null
        if (uri.port >= 0) "$host:${uri.port}" else host
    } ?: url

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

    fun parse(stored: String?): List<SavedHost> =
        stored.orEmpty().lines().map { it.trim() }.filter { it.isNotEmpty() }
            .map(::SavedHost).distinctBy { it.key }.take(LIMIT)

    fun store(hosts: List<SavedHost>): String = hosts.joinToString("\n") { it.url }

    fun opened(hosts: List<SavedHost>, url: String): List<SavedHost> {
        val latest = SavedHost(url)
        return (listOf(latest) + hosts.filter { it.key != latest.key }).take(LIMIT)
    }

    fun without(hosts: List<SavedHost>, key: String): List<SavedHost> = hosts.filter { it.key != key }
}
