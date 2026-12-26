package eu.kanade.tachiyomi.network

import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.Request
import okhttp3.RequestBody
import okio.BufferedSink
import org.junit.jupiter.api.AfterEach
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNotNull
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertThrows
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import java.io.IOException
import java.util.Base64
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

class BrowserFetchTest {
    private val req = Request.Builder().url("https://a.test/x").header("User-Agent", "u").header("X-Test", "1").build()

    @AfterEach
    fun resetBrowserFetch() {
        BrowserFetch.clear()
        BrowserFetch.clock = System::currentTimeMillis
        BrowserFetch.maxSessions = 3
        BrowserFetch.idleTtlMs = 3L * 60_000L
        BrowserFetch.sessionFactory = { _, _ -> throw AssertionError("unexpected real WebView in unit test") }
    }

    private class FakeSession(
        override val origin: String,
        var failReady: Boolean = false,
        var onEval: (Int, FakeSession) -> Unit = { id, _ ->
            BrowserFetch.Bridge().start(id, 200, """[["content-type","text/plain"]]""")
            BrowserFetch.Bridge().chunk(id, Base64.getEncoder().encodeToString("ok".toByteArray()))
            BrowserFetch.Bridge().end(id)
        },
    ) : BrowserFetch.ViewHandle {
        private val active = AtomicInteger(0)
        @Volatile override var lastUsedMs: Long = BrowserFetch.clock()
        @Volatile override var asked: Boolean = false
        @Volatile var destroyed = false
        @Volatile var evalCount = 0
        @Volatile var shown = false
        @Volatile var lastScript = ""
        override val activeRequests: Int get() = active.get()

        override fun isDestroyed(): Boolean = destroyed
        override fun markUsed(now: Long) { lastUsedMs = now }
        override fun beginRequest(now: Long) { active.incrementAndGet(); lastUsedMs = now }
        override fun endRequest(now: Long) { active.decrementAndGet(); lastUsedMs = now }
        override fun awaitReady(timeoutMs: Long) {
            if (failReady) throw java.util.concurrent.ExecutionException(IOException("challenge failed"))
        }
        override fun eval(script: String) {
            evalCount += 1
            lastScript = script
            val id = Regex("""const id = (\d+);""").find(script)!!.groupValues[1].toInt()
            onEval(id, this)
        }
        override fun showInteractive() { shown = true }
        override fun destroy() { destroyed = true }
    }

    @Test
    fun theBrowserOwnsItsHeaders() {
        val js = BrowserFetch.script(7, req, "https://a.test")
        assertTrue(js.contains("X-Test"))
        assertFalse(js.contains("User-Agent"))
        assertTrue(js.contains("b.start(id"))
        assertTrue(js.contains("b.chunk(id"))
        assertTrue(js.contains("b.end(id)"))
    }

    @Test
    fun aFetchReplyBecomesAResponse() {
        val reply = """{"status":404,"headers":[["content-type","text/plain"],["content-encoding","br"]],"body":"aGVsbG8="}"""
        val res = BrowserFetch.toResponse(req, reply)
        assertEquals(404, res.code)
        assertEquals("hello", res.body.string())
        assertNull(res.header("content-encoding"))
    }

    @Test
    fun aFailedFetchIsAnIOException() {
        assertThrows(IOException::class.java) { BrowserFetch.toResponse(req, """{"error":"TypeError: Load failed"}""") }
    }

    @Test
    fun hostNormalizationOriginKeyingAndReferrerSafety() {
        BrowserFetch.add("  CF.Example.COM. ")
        assertTrue(BrowserFetch.handles("cf.example.com"))
        assertTrue(BrowserFetch.handles("CF.EXAMPLE.COM"))
        assertTrue(BrowserFetch.remove("cf.example.com"))
        assertFalse(BrowserFetch.handles("cf.example.com"))

        assertEquals("https://a.test", BrowserFetch.originOf("https://A.TEST:443/p".toHttpUrl()))
        assertEquals("https://a.test:8443", BrowserFetch.originOf("https://a.test:8443/p".toHttpUrl()))
        assertEquals("http://[::1]:8080", BrowserFetch.originOf("http://[::1]:8080/p".toHttpUrl()))

        assertEquals("https://site.test/", BrowserFetch.safeReferrer("https://site.test", "https://site.test"))
        assertEquals("https://site.test/ch1", BrowserFetch.safeReferrer("https://site.test/ch1#frag", "https://site.test"))
        assertNull(BrowserFetch.safeReferrer("https://site.test/secret", "http://site.test"))
        assertNull(BrowserFetch.safeReferrer("https://user:pw@site.test/", "https://site.test"))
        assertNull(BrowserFetch.safeReferrer("https://other.test/page", "https://site.test"))
        assertTrue(BROWSER_FETCH_PASSED_JS.contains("application/json") || BROWSER_FETCH_PASSED_JS.contains("json"))
        assertTrue(BROWSER_FETCH_PASSED_JS.contains("'blank'"))
    }

    @Test
    fun streamsChunkedBodiesOver3MbAndDeletesTempFileOnClose() {
        val big = ByteArray(4 * 1024 * 1024) { (it % 251).toByte() }
        val chunkSize = 128 * 1024
        BrowserFetch.sessionFactory = { _, origin ->
            FakeSession(origin) { id, _ ->
                BrowserFetch.Bridge().start(id, 200, """[["content-type","application/octet-stream"]]""")
                var off = 0
                while (off < big.size) {
                    val end = minOf(off + chunkSize, big.size)
                    BrowserFetch.Bridge().chunk(id, Base64.getEncoder().encodeToString(big.copyOfRange(off, end)))
                    off = end
                }
                BrowserFetch.Bridge().end(id)
            }
        }
        val res = BrowserFetch.fetch(Request.Builder().url("https://big.test/img.bin").build())
        val got = res.use { it.body.bytes() }
        assertEquals(big.size, got.size)
        assertTrue(big.contentEquals(got))
        assertEquals(0, BrowserFetch.cacheDir().listFiles()?.size ?: 0)
    }

    @Test
    fun oneShotRequestBodySurvives403InteractiveRetry() {
        val writes = AtomicInteger(0)
        val oneShot = object : RequestBody() {
            override fun contentType() = "text/plain".toMediaType()
            override fun isOneShot() = true
            override fun writeTo(sink: BufferedSink) {
                if (writes.incrementAndGet() > 1) error("one-shot body consumed twice")
                sink.writeUtf8("payload-once")
            }
        }
        lateinit var sess: FakeSession
        BrowserFetch.sessionFactory = { _, origin ->
            sess = FakeSession(origin) { id, s ->
                val status = if (s.evalCount == 1) 403 else 200
                BrowserFetch.Bridge().start(id, status, """[["content-type","text/plain"]]""")
                BrowserFetch.Bridge().chunk(id, Base64.getEncoder().encodeToString("retried".toByteArray()))
                BrowserFetch.Bridge().end(id)
            }
            sess
        }
        val postReq = Request.Builder().url("https://retry.test/api").post(oneShot).build()
        val res = BrowserFetch.fetch(postReq)
        res.use { assertEquals(200, it.code); assertEquals("retried", it.body.string()) }
        assertEquals(1, writes.get())
        assertTrue(sess.shown)
        assertEquals(2, sess.evalCount)
        assertTrue(sess.lastScript.contains(Base64.getEncoder().encodeToString("payload-once".toByteArray())))
    }

    @Test
    fun evictsLruIdleTtlAndDestroysFailedSessions() {
        val now = AtomicLong(1_000L)
        BrowserFetch.clock = now::get
        BrowserFetch.maxSessions = 2
        BrowserFetch.idleTtlMs = 10_000L
        val created = mutableListOf<FakeSession>()
        BrowserFetch.sessionFactory = { _, origin ->
            FakeSession(origin, failReady = origin.contains("bad.test")).also { created += it }
        }

        // Failed view must be removed AND destroyed immediately.
        assertThrows(IOException::class.java) {
            BrowserFetch.fetch(Request.Builder().url("https://bad.test/").build())
        }
        assertTrue(created.last().destroyed)
        assertEquals(0, BrowserFetch.sessionCount())

        // Distinct origins (same host, different ports) must not collide.
        BrowserFetch.fetch(Request.Builder().url("https://one.test/").build()).close()
        now.addAndGet(100)
        BrowserFetch.fetch(Request.Builder().url("https://one.test:8443/").build()).close()
        assertEquals(2, BrowserFetch.sessionCount())

        // Adding a 3rd evicts LRU (https://one.test).
        now.addAndGet(100)
        BrowserFetch.fetch(Request.Builder().url("https://two.test/").build()).close()
        assertEquals(2, BrowserFetch.sessionCount())
        val firstOk = created.first { it.origin == "https://one.test" }
        assertTrue(firstOk.destroyed)

        // Idle TTL eviction.
        now.addAndGet(15_000)
        assertEquals(2, BrowserFetch.evictIdle())
        assertEquals(0, BrowserFetch.sessionCount())
        assertNotNull(created.find { it.origin == "https://two.test" && it.destroyed })

        // clear() resets hosts and views.
        BrowserFetch.add("two.test")
        BrowserFetch.fetch(Request.Builder().url("https://two.test/").build()).close()
        assertTrue(BrowserFetch.clear() >= 2)
        assertFalse(BrowserFetch.handles("two.test"))
        assertEquals(0, BrowserFetch.sessionCount())
    }

    @Test
    fun prepareFailureDoesNotLeakActiveRequestsAndDuplicateStartIsIgnored() {
        val now = AtomicLong(1_000L)
        BrowserFetch.clock = now::get
        BrowserFetch.idleTtlMs = 5_000L
        lateinit var sess: FakeSession
        BrowserFetch.sessionFactory = { _, origin ->
            FakeSession(origin).also { sess = it }
        }
        val failingBody = object : RequestBody() {
            override fun contentType() = "text/plain".toMediaType()
            override fun writeTo(sink: BufferedSink) { throw IOException("boom") }
        }
        assertThrows(IOException::class.java) {
            BrowserFetch.fetch(Request.Builder().url("https://leak.test/").post(failingBody).build())
        }
        assertEquals(0, sess.activeRequests)
        now.addAndGet(6_000L)
        assertEquals(1, BrowserFetch.evictIdle())
        assertTrue(sess.destroyed)

        // Duplicate start() is ignored (does not leak extra temp file), and clear() skips active body files.
        BrowserFetch.sessionFactory = { _, origin ->
            FakeSession(origin) { id, _ ->
                BrowserFetch.Bridge().start(id, 200, """[["content-type","text/plain"]]""")
                BrowserFetch.Bridge().start(id, 500, """[["content-type","text/plain"]]""")
                BrowserFetch.Bridge().chunk(id, Base64.getEncoder().encodeToString("first-start".toByteArray()))
                BrowserFetch.Bridge().end(id)
            }
        }
        val res = BrowserFetch.fetch(Request.Builder().url("https://dup.test/").build())
        try {
            assertEquals(200, res.code)
            assertEquals(1, BrowserFetch.cacheDir().listFiles()?.size ?: 0)
            BrowserFetch.clear()
            assertEquals(1, BrowserFetch.cacheDir().listFiles()?.size ?: 0, "unopened active body file must survive clear()")
            assertEquals("first-start", res.body.string())
        } finally {
            res.close()
        }
        assertEquals(0, BrowserFetch.cacheDir().listFiles()?.size ?: 0)
        assertTrue(BROWSER_FETCH_PASSED_JS.contains("/^https?:/.test(location.href"))
        assertTrue(BrowserFetch.script(BrowserFetch.PreparedRequest(1, "https://a.test", "GET", "{}", null, null)).contains("getReader"))
    }
}
