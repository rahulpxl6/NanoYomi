package eu.kanade.tachiyomi.source.online

import eu.kanade.tachiyomi.network.GET
import eu.kanade.tachiyomi.network.NetworkHelper
import eu.kanade.tachiyomi.source.CatalogueSource
import eu.kanade.tachiyomi.source.model.FilterList
import eu.kanade.tachiyomi.source.model.Page
import eu.kanade.tachiyomi.source.model.SChapter
import eu.kanade.tachiyomi.source.model.SManga
import okhttp3.Headers
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.OkHttpClient
import okhttp3.Request
import uy.kohesive.injekt.injectLazy
import java.net.URI
import java.security.MessageDigest
import java.util.Locale

abstract class HttpSource : CatalogueSource {
    protected val network: NetworkHelper by injectLazy()

    abstract val baseUrl: String
    open val homeUrl: String get() = baseUrl
    open val versionId: Int = 1

    // Same id scheme as Mihon, so ids match the repo index and other apps' backups.
    override val id: Long by lazy {
        val key = "${name.lowercase(Locale.ROOT)}/$lang/$versionId"
        val bytes = MessageDigest.getInstance("MD5").digest(key.toByteArray())
        (0..7).map { bytes[it].toLong() and 0xff shl 8 * (7 - it) }.reduce(Long::or) and Long.MAX_VALUE
    }

    val headers: Headers by lazy { headersBuilder().build() }
    open val client: OkHttpClient get() = network.cloudflareClient

    protected open fun headersBuilder(): Headers.Builder = Headers.Builder().add("User-Agent", network.defaultUserAgentProvider())

    override fun toString() = "$name (${lang.uppercase(Locale.ROOT)})"

    open suspend fun getImageUrl(page: Page): String =
        page.imageUrl ?: throw UnsupportedOperationException("$name does not resolve image urls")

    protected open fun imageRequest(page: Page): Request {
        val url = page.imageUrl?.takeIf { it.isNotBlank() }
            ?: throw IllegalArgumentException("Page ${page.index} has no imageUrl")
        return GET(url, headers)
    }

    /** The host calls this because imageRequest is protected. */
    internal fun hostImageRequest(page: Page): Request = imageRequest(page)

    fun SChapter.setUrlWithoutDomain(url: String) { this.url = stripDomain(url) }
    fun SManga.setUrlWithoutDomain(url: String) { this.url = stripDomain(url) }

    abstract fun getMangaUrl(manga: SManga): String
    abstract fun getChapterUrl(chapter: SChapter): String

    override val supportsRelatedMangas: Boolean get() = false
    override val disableRelatedMangasBySearch: Boolean get() = false
    override val disableRelatedMangas: Boolean get() = false
    override suspend fun fetchRelatedMangaList(manga: SManga): List<SManga> = emptyList()
    override fun getFilterList() = FilterList()

    internal fun stripDomain(orig: String): String {
        val trimmed = orig.trim()
        val schemeSep = trimmed.indexOf("://")
        val normalized = if (schemeSep >= 0) {
            val authEnd = trimmed.indexOfAny(charArrayOf('/', '?', '#', '\\'), schemeSep + 3)
            if (authEnd < 0) trimmed else {
                val head = trimmed.substring(0, authEnd)
                val tail = trimmed.substring(authEnd).replace("\\", "/")
                head + tail
            }
        } else {
            trimmed.replace("\\", "/")
        }
        val escaped = normalized
            .replace(" ", "%20")
            .replace("|", "%7C")
            .replace("^", "%5E")
            .replace("`", "%60")
            .replace("{", "%7B")
            .replace("}", "%7D")
            .replace("<", "%3C")
            .replace(">", "%3E")
            .replace("\"", "%22")
        return try {
            val uri = URI(escaped)
            buildString {
                append(uri.rawPath ?: "")
                uri.rawQuery?.let { append('?').append(it) }
                uri.rawFragment?.let { append('#').append(it) }
            }
        } catch (_: Exception) {
            val parsed = escaped.toHttpUrlOrNull() ?: return orig
            buildString {
                append(parsed.encodedPath)
                parsed.encodedQuery?.let { append('?').append(it) }
                parsed.encodedFragment?.let { append('#').append(it) }
            }
        }
    }
}
