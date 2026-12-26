package yomi.host

import android.app.Application
import android.webkit.URLUtil
import eu.kanade.tachiyomi.network.BrowserFetch
import eu.kanade.tachiyomi.network.JavaScriptEngine
import eu.kanade.tachiyomi.network.NetworkHelper
import eu.kanade.tachiyomi.network.RateLimitInterceptor
import eu.kanade.tachiyomi.source.model.SChapter
import eu.kanade.tachiyomi.source.model.SManga
import eu.kanade.tachiyomi.source.online.HttpSource
import kotlinx.coroutines.runBlocking
import okhttp3.OkHttpClient
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.Response
import okhttp3.ResponseBody.Companion.toResponseBody
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNotEquals
import org.junit.jupiter.api.Assertions.assertThrows
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import uy.kohesive.injekt.Injekt
import uy.kohesive.injekt.api.addSingleton
import uy.kohesive.injekt.api.get
import java.util.Locale

class LocaleRootAndJsTest {
    private class DummySource(override val name: String, override val lang: String) : HttpSource() {
        override val baseUrl = "https://example.test"
        override val supportsLatest = false
        override fun getMangaUrl(manga: SManga) = baseUrl + manga.url
        override fun getChapterUrl(chapter: SChapter) = baseUrl + chapter.url
        override suspend fun getPopularManga(page: Int) = throw UnsupportedOperationException()
        override suspend fun getLatestUpdates(page: Int) = throw UnsupportedOperationException()
        override suspend fun getSearchManga(page: Int, query: String, filters: eu.kanade.tachiyomi.source.model.FilterList) = throw UnsupportedOperationException()
        override suspend fun getMangaUpdate(manga: SManga, chapters: List<SChapter>, needsDetails: Boolean, needsChapters: Boolean) = throw UnsupportedOperationException()
        override suspend fun getPageList(chapter: SChapter) = throw UnsupportedOperationException()
    }

    @Test
    fun turkishLocaleDoesNotCorruptIdsHeadersOrUrls() {
        val prev = Locale.getDefault()
        try {
            Locale.setDefault(Locale.ROOT)
            val rootSrc = DummySource("INDIGO Comics", "id")
            val rootId = rootSrc.id
            val rootStr = rootSrc.toString()

            Locale.setDefault(Locale.forLanguageTag("tr-TR"))
            val trSrc = DummySource("INDIGO Comics", "id")
            assertEquals(rootId, trSrc.id, "HttpSource.id must be locale-invariant")
            assertEquals(rootStr, trSrc.toString(), "HttpSource.toString must be locale-invariant")

            assertTrue(URLUtil.isValidUrl("FILE:///tmp/a.png"))
            assertTrue(URLUtil.isValidUrl("JAVASCRIPT:void(0)"))

            val req = Request.Builder()
                .url("https://example.test/api")
                .header("Origin", "https://evil.test")
                .header("Host", "spoof.test")
                .header("X-Custom", "ok")
                .build()
            val js = BrowserFetch.script(1, req, "https://example.test")
            assertFalse(js.contains(""""Origin""""), "Origin header must be stripped under tr_TR")
            assertFalse(js.contains(""""Host""""), "Host header must be stripped under tr_TR")
            assertTrue(js.contains(""""X-Custom""""), "safe header must stay")

            val resp = BrowserFetch.toResponse(
                req,
                """{"status":200,"headers":[["Content-Encoding","gzip"],["X-Ok","1"]],"body":""}""",
            )
            assertTrue(resp.header("Content-Encoding") == null)
            assertEquals("1", resp.header("X-Ok"))
        } finally {
            Locale.setDefault(prev)
        }
    }

    @Test
    fun quickJsEngineEvaluatesTimeoutsAndGuardsCycles() = runBlocking {
        val engine = JavaScriptEngine(Application())
        assertEquals(3, engine.evaluate<Int>("1 + 2"))
        assertEquals("hi", engine.evaluate<String>("'h' + 'i'"))

        val start = System.currentTimeMillis()
        assertThrows(Exception::class.java) {
            runBlocking { engine.evaluateWithTimeout<Any?>("while (true) {}", 250L) }
        }
        val elapsed = System.currentTimeMillis() - start
        assertTrue(elapsed < 4_000L, "JS loop should interrupt quickly (took ${elapsed}ms)")

        val cyclic = ArrayList<Any?>()
        cyclic.add(cyclic)
        val converted = app.cash.quickjs.toJava(cyclic) as Array<*>
        assertEquals(1, converted.size)
        assertEquals(null, converted[0])
    }

    @Test
    fun networkHelperBuildAndRateLimiterMatchContract() {
        val dir = java.nio.file.Files.createTempDirectory("yomi-nh-test").toFile()
        val prevDir = android.content.Context().dataDir
        val existing = runCatching { Injekt.get<NetworkHelper>() }.getOrNull()
        try {
            android.content.Context.setDataDir(dir)
            val nh = NetworkHelper(Application())
            if (existing == null) Injekt.addSingleton(nh)
            assertEquals(NetworkHelper.USER_AGENT, Injekt.get<NetworkHelper>().defaultUserAgentProvider())
            assertTrue(nh.cloudflareClient === nh.client)
            assertNotEquals("Pixel 9", android.os.Build.MODEL)
            assertFalse(android.webkit.WebSettings.getDefaultUserAgent(Application()).contains("Android 16"))
        } finally {
            android.content.Context.setDataDir(prevDir)
            if (existing != null) dir.deleteRecursively() else dir.deleteOnExit()
        }

        val client = OkHttpClient.Builder()
            .addInterceptor(RateLimitInterceptor(maxRequests = 2, windowMs = 200L))
            .addInterceptor { chain ->
                Response.Builder()
                    .request(chain.request())
                    .protocol(Protocol.HTTP_1_1)
                    .code(200)
                    .message("OK")
                    .body("".toResponseBody())
                    .build()
            }
            .build()
        val req = Request.Builder().url("https://ratelimit.example.test/").build()
        val t0 = System.nanoTime()
        repeat(3) { client.newCall(req).execute().close() }
        val elapsedMs = (System.nanoTime() - t0) / 1_000_000L
        assertTrue(elapsedMs >= 140L, "expected rate limiter to delay 3rd request (took ${elapsedMs}ms)")

        // Range requests must not receive an injected Accept-Encoding header.
        var seenAcceptEncoding: String? = "UNSET"
        val rangeClient = OkHttpClient.Builder()
            .addInterceptor(eu.kanade.tachiyomi.network.RangeSafeCompressionInterceptor(okhttp3.brotli.Brotli, okhttp3.zstd.Zstd, okhttp3.Gzip))
            .addInterceptor { chain ->
                seenAcceptEncoding = chain.request().header("Accept-Encoding")
                Response.Builder()
                    .request(chain.request())
                    .protocol(Protocol.HTTP_1_1)
                    .code(206)
                    .message("Partial Content")
                    .body("".toResponseBody())
                    .build()
            }
            .build()
        rangeClient.newCall(Request.Builder().url("https://range.example.test/f").header("Range", "bytes=0-10").build()).execute().close()
        assertEquals(null, seenAcceptEncoding)
        rangeClient.newCall(Request.Builder().url("https://range.example.test/f").build()).execute().close()
        assertTrue(seenAcceptEncoding!!.contains("br") && seenAcceptEncoding!!.contains("zstd"))
    }
}
