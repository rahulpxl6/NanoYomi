package yomi.host

import android.app.Application
import android.app.Dialog
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.net.Uri
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.text.Layout
import android.text.StaticLayout
import android.text.TextPaint
import android.webkit.ConsoleMessage
import android.webkit.WebChromeClient
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.preference.EditTextPreference
import androidx.preference.MultiSelectListPreference
import androidx.preference.PreferenceScreen
import androidx.preference.SwitchPreferenceCompat
import eu.kanade.tachiyomi.network.CloudflareChallengeException
import eu.kanade.tachiyomi.network.CloudflareInterceptor
import eu.kanade.tachiyomi.network.NetworkHelper
import eu.kanade.tachiyomi.source.ConfigurableSource
import eu.kanade.tachiyomi.source.Source
import eu.kanade.tachiyomi.source.model.Filter
import eu.kanade.tachiyomi.source.model.FilterList
import eu.kanade.tachiyomi.source.model.SChapter
import eu.kanade.tachiyomi.source.model.SManga
import eu.kanade.tachiyomi.source.online.HttpSource
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import me.zhanghai.android.libarchive.Archive
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.Response
import okhttp3.ResponseBody.Companion.toResponseBody
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNotNull
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertThrows
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import uy.kohesive.injekt.Injekt
import uy.kohesive.injekt.api.addSingleton
import uy.kohesive.injekt.api.get
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.PrintStream
import java.lang.reflect.InvocationHandler
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.IntBuffer
import java.nio.file.Files
import java.util.Locale
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference

class HostCoverage31eTest {
    private interface MsgProxy {
        fun getData(): String
    }

    @Test
    fun hostHandleRejectsBadOpsAndUpdatesNetworkSettings() = runBlocking {
        val dir = Files.createTempDirectory("yomi-host-31e").toFile()
        val prevDir = Context().dataDir
        val existing = runCatching { Injekt.get<NetworkHelper>() }.getOrNull()
        val nh = existing ?: NetworkHelper(Application().also { Context.setDataDir(dir) }).also { Injekt.addSingleton(it) }
        val prevDoh = nh.doh.endpoint
        val prevDsEnabled = nh.dataSaver.enabled
        val prevDsQuality = nh.dataSaver.quality
        val prevDsProxy = nh.dataSaver.proxyPrefix
        val prevDsAllowHttp = nh.dataSaver.allowHttpProxy
        try {
            Context.setDataDir(dir)
            nh.clearAll()
            val host = Host()
            assertThrows(IllegalArgumentException::class.java) {
                runBlocking { host.handle(buildJsonObject { put("op", "nope") }) }
            }
            assertThrows(IllegalArgumentException::class.java) {
                runBlocking { host.handle(buildJsonObject { put("op", "unload") }) }
            }
            assertEquals(JsonPrimitive(false), host.handle(buildJsonObject { put("op", "unload"); put("pkg", "missing.pkg") }))
            assertEquals(JsonPrimitive(true), host.handle(buildJsonObject { put("op", "setDoh"); put("url", "https://dns.google/dns-query") }))
            assertEquals("https://dns.google/dns-query", nh.doh.endpoint)
            assertEquals(JsonPrimitive(true), host.handle(buildJsonObject { put("op", "setDoh"); put("url", "") }))
            assertNull(nh.doh.endpoint)
            assertEquals(
                JsonPrimitive(true),
                host.handle(
                    buildJsonObject {
                        put("op", "setDataSaver")
                        put("enabled", true)
                        put("quality", 120) // clamped to 90
                        put("proxy", "https://proxy.test/")
                        put("allowHttp", false)
                    },
                ),
            )
            assertTrue(nh.dataSaver.enabled)
            assertEquals(90, nh.dataSaver.quality)
            assertEquals("https://proxy.test/", nh.dataSaver.proxyPrefix)
            assertFalse(nh.dataSaver.allowHttpProxy)
            assertEquals(
                JsonPrimitive(true),
                host.handle(
                    buildJsonObject {
                        put("op", "setMangaDexAuth")
                        put("accessToken", "tok")
                        put("expiresAt", System.currentTimeMillis() + 60_000L)
                    },
                ),
            )
            // Verify setMangaDexAuth actually wired the Authorization header onto api.mangadex.org.
            val mdClient = OkHttpClient.Builder()
                .addInterceptor(nh.mangaDexAuth)
                .addInterceptor { chain ->
                    Response.Builder().request(chain.request()).protocol(Protocol.HTTP_1_1).code(200).message("OK").body("".toResponseBody()).build()
                }
                .build()
            mdClient.newCall(Request.Builder().url("https://api.mangadex.org/manga").build()).execute().use { r ->
                assertEquals("Bearer tok", r.request.header("Authorization"))
            }
            assertEquals(JsonPrimitive(true), host.handle(buildJsonObject { put("op", "setCookies"); put("url", "https://exp.test/"); put("cookies", buildJsonArray { add(JsonPrimitive("dead=1; Max-Age=0")); add(JsonPrimitive("live=2; Path=/")) }) }))
            val cookies = host.handle(buildJsonObject { put("op", "cookies"); put("url", "https://exp.test/") }).jsonArray
            assertEquals(1, cookies.size)
            assertEquals("live=2", cookies[0].jsonPrimitive.content)
            assertEquals(JsonPrimitive(true), host.handle(buildJsonObject { put("op", "setUserAgent"); put("url", "https://ua.test/"); put("userAgent", "CustomUA/9") }))
            assertEquals("CustomUA/9", nh.userAgents.forHost("ua.test"))
            assertEquals(JsonPrimitive(true), host.handle(buildJsonObject { put("op", "clearCookies") }))
            assertTrue(host.handle(buildJsonObject { put("op", "cookies"); put("url", "https://exp.test/") }).jsonArray.isEmpty())

            // Unsigned JAR must be rejected by load().
            val unsignedJar = File(dir, "unsigned.jar")
            java.util.jar.JarOutputStream(unsignedJar.outputStream()).use { jos ->
                jos.putNextEntry(java.util.jar.JarEntry("AndroidManifest.xml"))
                jos.write("""<manifest package="bad.unsigned"><application/></manifest>""".toByteArray())
            }
            assertThrows(SecurityException::class.java) {
                runBlocking {
                    host.handle(buildJsonObject { put("op", "load"); put("jar", unsignedJar.path); put("signingKey", "0".repeat(64)) })
                }
            }
        } finally {
            nh.doh.endpoint = prevDoh
            nh.dataSaver.enabled = prevDsEnabled
            nh.dataSaver.quality = prevDsQuality
            nh.dataSaver.proxyPrefix = prevDsProxy
            nh.dataSaver.allowHttpProxy = prevDsAllowHttp
            nh.mangaDexAuth.set("", 0L)
            nh.clearAll()
            Context.setDataDir(prevDir)
            if (existing != null) dir.deleteRecursively() else dir.deleteOnExit()
        }
    }

    @Test
    fun cloudflareInterceptorThrowsClosesBodyAndFallsBackToHeaderUa() {
        val dir = Files.createTempDirectory("yomi-cf-31e").toFile()
        val prevDir = Context().dataDir
        val existing = runCatching { Injekt.get<NetworkHelper>() }.getOrNull()
        val nh = existing ?: NetworkHelper(Application().also { Context.setDataDir(dir) }).also { Injekt.addSingleton(it) }
        try {
            Context.setDataDir(dir)
            val bodyClosed = AtomicBoolean(false)
            val solvedUa = "Mozilla/5.0 Chrome/142.0.0.0 SolvedUA/1.0"
            nh.userAgents.set("cf.test", solvedUa)
            val client = OkHttpClient.Builder()
                .addInterceptor(CloudflareInterceptor())
                .addInterceptor { chain ->
                    val body = object : okhttp3.ResponseBody() {
                        override fun contentType() = "text/html".toMediaType()
                        override fun contentLength() = -1L
                        override fun source() = okio.Buffer().writeUtf8("<html><title>Just a moment</title></html>")
                        override fun close() {
                            bodyClosed.set(true)
                            super.close()
                        }
                    }
                    Response.Builder()
                        .request(chain.request())
                        .protocol(Protocol.HTTP_1_1)
                        .code(403)
                        .message("Forbidden")
                        .header("Server", "Cloudflare")
                        .header("Content-Type", "text/html")
                        .body(body)
                        .build()
                }
                .build()
            val ex = assertThrows(CloudflareChallengeException::class.java) {
                client.newCall(Request.Builder().url("https://cf.test/ch1").build()).execute()
            }
            assertEquals(solvedUa, ex.userAgent)
            assertEquals("https://cf.test/ch1", ex.url)
            assertTrue(bodyClosed.get(), "CloudflareInterceptor must close challenge response body")

            // Without override, falls back to request User-Agent header.
            val exFallback = assertThrows(CloudflareChallengeException::class.java) {
                client.newCall(Request.Builder().url("https://other-cf.test/ch1").header("User-Agent", "ReqUA/1").build()).execute()
            }
            assertEquals("ReqUA/1", exFallback.userAgent)
            nh.userAgents.clear()
        } finally {
            nh.userAgents.clear()
            Context.setDataDir(prevDir)
            if (existing != null) dir.deleteRecursively() else dir.deleteOnExit()
        }
    }

    @Test
    fun manifestParserRejectsTruncatedBinaryAxmlAndHandlesFloatAttr() {
        val badHdr = ByteBuffer.allocate(8).order(ByteOrder.LITTLE_ENDIAN)
            .putShort(0x0003).putShort(8).putInt(999).array()
        assertThrows(Exception::class.java) {
            ManifestParser.parse(badHdr)
        }
        // Real binary AXML with TYPE_FLOAT (0x04) attribute inside <meta-data>.
        val strings = listOf(
            "http://schemas.android.com/apk/res/android",
            "manifest", "package", "com.float.ext",
            "application", "meta-data", "name", "value", "tachiyomi.extension.lib.version",
        )
        fun idx(s: String) = strings.indexOf(s)
        val ns = idx("http://schemas.android.com/apk/res/android")
        val strData = java.io.ByteArrayOutputStream()
        val offsets = IntArray(strings.size)
        for ((i, s) in strings.withIndex()) {
            offsets[i] = strData.size()
            val b = s.toByteArray(Charsets.UTF_8)
            strData.write(s.length)
            strData.write(b.size)
            strData.write(b)
            strData.write(0)
        }
        while (strData.size() % 4 != 0) strData.write(0)
        val stringsStart = 28 + strings.size * 4
        val poolSize = stringsStart + strData.size()
        val pool = ByteBuffer.allocate(poolSize).order(ByteOrder.LITTLE_ENDIAN).apply {
            putShort(0x0001).putShort(28).putInt(poolSize).putInt(strings.size).putInt(0).putInt(1 shl 8).putInt(stringsStart).putInt(0)
            offsets.forEach { putInt(it) }
            put(strData.toByteArray())
        }.array()
        fun startElem(name: String, attrs: List<Triple<Int, String, Pair<Int, Int>>>): ByteArray {
            val size = 36 + attrs.size * 20
            return ByteBuffer.allocate(size).order(ByteOrder.LITTLE_ENDIAN).apply {
                putShort(0x0102).putShort(16).putInt(size).putInt(1).putInt(-1).putInt(-1).putInt(idx(name))
                putShort(20).putShort(20).putShort(attrs.size.toShort()).putShort(0).putShort(0).putShort(0)
                for ((aNs, aName, tv) in attrs) {
                    putInt(aNs).putInt(idx(aName)).putInt(if (tv.first == 0x03) tv.second else -1)
                    putShort(8).put(0).put(tv.first.toByte()).putInt(tv.second)
                }
            }.array()
        }
        val floatBits = java.lang.Float.floatToRawIntBits(1.6f)
        val chunks = listOf(
            pool,
            startElem("manifest", listOf(Triple(-1, "package", 0x03 to idx("com.float.ext")))),
            startElem("application", emptyList()),
            startElem("meta-data", listOf(Triple(ns, "name", 0x03 to idx("tachiyomi.extension.lib.version")), Triple(ns, "value", 0x04 to floatBits))),
        )
        val total = 8 + chunks.sumOf { it.size }
        val axml = ByteBuffer.allocate(total).order(ByteOrder.LITTLE_ENDIAN).apply {
            putShort(0x0003).putShort(8).putInt(total)
            chunks.forEach { put(it) }
        }.array()
        val parsed = ManifestParser.parse(axml)
        assertEquals("com.float.ext", parsed.pkg)
        assertEquals("1.6", parsed.extLibVersion)
    }

    @Test
    fun filtersRoundTripAllEightTypesAndClampBounds() {
        val header = object : Filter.Header("H") {}
        val sep = object : Filter.Separator() {}
        val select = object : Filter.Select<String>("Sel", arrayOf("a", "b"), 0) {}
        val emptySelect = object : Filter.Select<String>("Empty", emptyArray(), 0) {}
        val text = object : Filter.Text("Txt", "def") {}
        val cb = object : Filter.CheckBox("Cb", false) {}
        val tri = object : Filter.TriState("Tri", 0) {}
        val sort = object : Filter.Sort("Sort", arrayOf("New", "Old"), null) {}
        val group = object : Filter.Group<Filter<*>>("Grp", listOf(object : Filter.CheckBox("Sub", false) {})) {}
        val list = FilterList(header, sep, select, emptySelect, text, cb, tri, sort, group)

        val serialized = list.toJson()
        assertEquals(9, serialized.size)
        assertEquals("header", serialized[0].jsonObject["type"]?.jsonPrimitive?.content)
        assertEquals("separator", serialized[1].jsonObject["type"]?.jsonPrimitive?.content)
        assertTrue(serialized[7].jsonObject["state"] is JsonNull)

        list.applyJson(
            buildJsonArray {
                add(buildJsonObject {})
                add(buildJsonObject {})
                add(buildJsonObject { put("state", 99) }) // clamped to 1
                add(buildJsonObject { put("state", 5) }) // empty values -> no crash
                add(buildJsonObject { put("state", "hi") })
                add(buildJsonObject { put("state", true) })
                add(buildJsonObject { put("state", -5) }) // clamped to 0
                add(buildJsonObject { put("state", buildJsonObject { put("index", 99); put("ascending", false) }) })
                add(buildJsonObject { put("filters", buildJsonArray { add(buildJsonObject { put("state", true) }) }) })
            },
        )
        assertEquals(1, select.state)
        assertEquals("hi", text.state)
        assertTrue(cb.state)
        assertEquals(0, tri.state)
        assertEquals(Filter.Sort.Selection(1, false), sort.state)
        assertTrue((group.state[0] as Filter.CheckBox).state)
    }

    @Test
    fun settingsMultiSelectEditTextTwoStateAndRejectedChangeListener() {
        val dir = Files.createTempDirectory("yomi-set-31e").toFile()
        val prevDir = Context().dataDir
        try {
            Context.setDataDir(dir)
            val src = object : Source, ConfigurableSource {
                override val id = 888999L
                override val name = "SetExt"
                override val supportsLatest = false
                override suspend fun getPopularManga(page: Int) = TODO()
                override suspend fun getLatestUpdates(page: Int) = TODO()
                override suspend fun getSearchManga(page: Int, query: String, filters: FilterList) = TODO()
                override suspend fun getMangaUpdate(manga: SManga, chapters: List<SChapter>, needsDetails: Boolean, needsChapters: Boolean) = TODO()
                override suspend fun getPageList(chapter: SChapter) = TODO()
                override fun setupPreferenceScreen(screen: PreferenceScreen) {
                    screen.addPreference(
                        SwitchPreferenceCompat(screen.context).apply {
                            key = "sw"
                            summaryOn = "ON"
                            summaryOff = "OFF"
                            setOnPreferenceChangeListener { _, newValue -> newValue == true } // refuse false
                        },
                    )
                    screen.addPreference(
                        MultiSelectListPreference(screen.context).apply {
                            key = "multi"
                            entries = arrayOf("One", "Two")
                            entryValues = arrayOf("1", "2")
                        },
                    )
                    screen.addPreference(
                        EditTextPreference(screen.context).apply {
                            key = "txt"
                            setDefaultValue("abc")
                        },
                    )
                }
            }
            assertThrows(IllegalArgumentException::class.java) { setSetting(src, "sw", JsonPrimitive("yes")) }
            setSetting(src, "sw", JsonPrimitive(true))
            assertEquals(JsonPrimitive(false), setSetting(src, "sw", JsonPrimitive(false)))
            assertThrows(IllegalArgumentException::class.java) {
                setSetting(src, "multi", buildJsonArray { add(JsonPrimitive("99")) })
            }
            setSetting(src, "multi", buildJsonArray { add(JsonPrimitive("1")); add(JsonPrimitive("2")) })
            setSetting(src, "txt", JsonNull)
            val all = settingsOf(src).jsonArray.associate { it.jsonObject["key"]!!.jsonPrimitive.content to it.jsonObject }
            assertTrue(all["sw"]!!["value"]!!.jsonPrimitive.boolean)
            assertEquals("ON", all["sw"]!!["summaryOn"]!!.jsonPrimitive.content)
            assertEquals(setOf("1", "2"), all["multi"]!!["value"]!!.jsonArray.map { it.jsonPrimitive.content }.toSet())
            assertEquals("", all["txt"]!!["value"]!!.jsonPrimitive.content)
        } finally {
            Context.setDataDir(prevDir)
            dir.deleteRecursively()
        }
    }

    @Test
    fun webViewsOnEventRoutesMessageConsoleRequestAndPresentClosed() {
        val dir = Files.createTempDirectory("yomi-wv-31e").toFile()
        val prevDir = Context().dataDir
        try {
            Context.setDataDir(dir)
            val started = CountDownLatch(1)
            val finished = CountDownLatch(1)
            val consoleLevel = AtomicReference<ConsoleMessage.MessageLevel>()
            val msgValues = java.util.Collections.synchronizedList(mutableListOf<String>())
            val goneCrashed = AtomicBoolean(false)
            val goneLatch = CountDownLatch(1)
            val interceptLatch = CountDownLatch(3)
            val buf = ByteArrayOutputStream()
            val prevOut = runCatching { yomi.host.Protocol.out }.getOrNull()
            yomi.host.Protocol.out = object : PrintStream(buf, true, Charsets.UTF_8) {
                override fun println(x: String?) {
                    synchronized(buf) { super.println(x) }
                    if (x != null && x.contains(""""wv":"intercept"""")) interceptLatch.countDown()
                }
            }
            val prev = Locale.getDefault()
            val viewRef = AtomicReference<WebView?>()
            try {
                Locale.setDefault(Locale.forLanguageTag("tr-TR"))
                try {
                    val view = WebView(Application()).also { viewRef.set(it) }
                    view.setWebViewClient(
                        object : WebViewClient() {
                            override fun onPageStarted(v: WebView?, url: String?, favicon: Bitmap?) { started.countDown() }
                            override fun onPageFinished(v: WebView?, url: String?) { finished.countDown() }
                            override fun shouldInterceptRequest(v: WebView?, request: WebResourceRequest?): WebResourceResponse? {
                                return when (request?.url?.getPath()) {
                                    "/pass" -> null
                                    "/err" -> WebResourceResponse("text/plain", "utf-8", 500, "Err", emptyMap(), null)
                                    else -> WebResourceResponse("text/plain", "utf-8", 200, "OK", mapOf("X-H" to "1"), ByteArrayInputStream("body".toByteArray()))
                                }
                            }
                            override fun onRenderProcessGone(v: WebView?, detail: android.webkit.RenderProcessGoneDetail?): Boolean {
                                goneCrashed.set(detail?.didCrash() == true)
                                goneLatch.countDown()
                                return true
                            }
                        },
                    )
                    view.setWebChromeClient(
                        object : WebChromeClient() {
                            override fun onConsoleMessage(msg: ConsoleMessage): Boolean {
                                consoleLevel.set(msg.messageLevel())
                                return true
                            }
                        },
                    )
                    view.addMessageListener(
                        "bridge",
                        listOf("https://allowed.test"),
                        InvocationHandler { _, _, args ->
                            val msgHandler = args[1] as InvocationHandler
                            val getData = MsgProxy::class.java.getMethod("getData")
                            msgValues.add(msgHandler.invoke(null, getData, null) as String)
                            null
                        },
                    )
                    val dlg = Dialog(Application())
                    dlg.setContentView(view)
                    val cancelled = CountDownLatch(1)
                    dlg.setOnCancelListener { cancelled.countDown() }
                    dlg.show()

                    WebViews.onEvent(buildJsonObject { put("wvEvent", "pageStarted"); put("view", view.id); put("url", "https://allowed.test") })
                    WebViews.onEvent(buildJsonObject { put("wvEvent", "pageFinished"); put("view", view.id); put("url", "https://allowed.test") })
                    WebViews.onEvent(buildJsonObject { put("wvEvent", "console"); put("view", view.id); put("level", "warning"); put("message", "hi") })
                    // Disallowed origin must be ignored; allowed origin delivered exactly once.
                    WebViews.onEvent(buildJsonObject { put("wvEvent", "message"); put("view", view.id); put("name", "bridge"); put("origin", "https://evil.test"); put("data", "bad") })
                    WebViews.onEvent(buildJsonObject { put("wvEvent", "message"); put("view", view.id); put("name", "bridge"); put("origin", "https://allowed.test"); put("data", "good") })
                    WebViews.onEvent(buildJsonObject { put("wvEvent", "request"); put("view", view.id); put("id", "r1"); put("url", "https://allowed.test/a"); put("method", "GET") })
                    WebViews.onEvent(buildJsonObject { put("wvEvent", "request"); put("view", view.id); put("id", "r2"); put("url", "https://allowed.test/pass"); put("method", "GET") })
                    WebViews.onEvent(buildJsonObject { put("wvEvent", "request"); put("view", view.id); put("id", "r3"); put("url", "https://allowed.test/err"); put("method", "GET") })
                    WebViews.onEvent(buildJsonObject { put("wvEvent", "presentClosed"); put("view", view.id) })
                    WebViews.onEvent(buildJsonObject { put("wvEvent", "gone"); put("view", view.id); put("crashed", true) })

                    assertTrue(started.await(3, TimeUnit.SECONDS))
                    assertTrue(finished.await(3, TimeUnit.SECONDS))
                    assertTrue(interceptLatch.await(3, TimeUnit.SECONDS))
                    assertTrue(cancelled.await(3, TimeUnit.SECONDS))
                    assertTrue(goneLatch.await(3, TimeUnit.SECONDS))
                    assertEquals(ConsoleMessage.MessageLevel.WARNING, consoleLevel.get())
                    assertEquals(listOf("good"), msgValues.toList())
                    assertTrue(goneCrashed.get())
                } finally {
                    viewRef.get()?.destroy()
                    Locale.setDefault(prev)
                }
            } finally {
                if (prevOut != null) yomi.host.Protocol.out = prevOut
            }
            val lines = synchronized(buf) { buf.toString(Charsets.UTF_8) }.lines().filter { it.isNotBlank() }
            val intercepts = lines.map { kotlinx.serialization.json.Json.parseToJsonElement(it).jsonObject }.filter { it["wv"]?.jsonPrimitive?.content == "intercept" }
            val r1 = intercepts.first { it["id"]?.jsonPrimitive?.content == "r1" }
            assertEquals(200, r1["status"]?.jsonPrimitive?.int)
            assertEquals("OK", r1["reason"]?.jsonPrimitive?.content)
            assertEquals("1", r1["headers"]?.jsonObject?.get("X-H")?.jsonPrimitive?.content)
            val bodyFile = File(r1["bodyFile"]!!.jsonPrimitive.content)
            assertEquals("body", bodyFile.readText())
            bodyFile.delete()
            assertTrue(intercepts.first { it["id"]?.jsonPrimitive?.content == "r2" }["pass"]!!.jsonPrimitive.boolean)
            assertTrue(intercepts.first { it["id"]?.jsonPrimitive?.content == "r3" }["error"]!!.jsonPrimitive.boolean)
            WebViews.wvInterceptDir().deleteRecursively()
        } finally {
            Context.setDataDir(prevDir)
            dir.deleteRecursively()
        }
    }

    @Test
    fun httpSourceTurkishLocaleFilePrefsTypesAndHandlerEdgeCases() {
        val dir = Files.createTempDirectory("yomi-misc-31e").toFile()
        val prevDir = Context().dataDir
        val existing = runCatching { Injekt.get<NetworkHelper>() }.getOrNull()
        try {
            Context.setDataDir(dir)
            if (existing == null) {
                Injekt.addSingleton(NetworkHelper(Application()))
            }
            val prev = Locale.getDefault()
            Locale.setDefault(Locale.forLanguageTag("tr-TR"))
            try {
                val src = object : HttpSource() {
                    override val name = "ISTANBUL"
                    override val baseUrl = "https://istanbul.test"
                    override val lang = "id"
                    override val supportsLatest = false
                    override fun getMangaUrl(manga: SManga) = baseUrl + manga.url
                    override fun getChapterUrl(chapter: SChapter) = baseUrl + chapter.url
                    override suspend fun getPopularManga(page: Int) = TODO()
                    override suspend fun getLatestUpdates(page: Int) = TODO()
                    override suspend fun getSearchManga(page: Int, query: String, filters: FilterList) = TODO()
                    override suspend fun getMangaUpdate(manga: SManga, chapters: List<SChapter>, needsDetails: Boolean, needsChapters: Boolean) = TODO()
                    override suspend fun getPageList(chapter: SChapter) = TODO()
                }
                val ch = SChapter.create()
                src.run { ch.setUrlWithoutDomain("https://istanbul.test/TITLE/chapter-1?a=1#frag") }
                assertEquals("/TITLE/chapter-1?a=1#frag", ch.url)
                assertEquals(NetworkHelper.USER_AGENT, src.headers["User-Agent"])
            } finally {
                Locale.setDefault(prev)
            }

            // FilePreferences typed round-trip, defensive getAll() copy, and editor reset.
            val prefs = Context().getSharedPreferences("types", Context.MODE_PRIVATE)
            val ed = prefs.edit()
            assertTrue(
                ed.putInt("i", 7).putLong("l", 9_000_000_000L).putFloat("f", 2.5f).putBoolean("b", true)
                    .putString("s", "v").putStringSet("set", setOf("a")).commit(),
            )
            assertTrue(ed.putString("s2", "w").commit()) // must NOT replay prior edits
            assertEquals(7, prefs.getInt("i", 0))
            assertEquals(9_000_000_000L, prefs.getLong("l", 0L))
            assertEquals(2.5f, prefs.getFloat("f", 0f))
            assertTrue(prefs.getBoolean("b", false))
            assertEquals("w", prefs.getString("s2", null))
            @Suppress("UNCHECKED_CAST")
            (prefs.getAll()["set"] as MutableSet<String>).add("MUTATED")
            assertEquals(setOf("a"), prefs.getStringSet("set", emptySet()))

            // Handler / Looper / HandlerThread edge cases (gate looper thread for deterministic FIFO/front ordering).
            val unstarted = HandlerThread("not-started")
            assertNull(unstarted.looper)
            val ht = HandlerThread("edge-looper").apply { start() }
            try {
                val h = Handler(ht.looper)
                val order = java.util.Collections.synchronizedList(mutableListOf<String>())
                val gateEntered = CountDownLatch(1)
                val releaseGate = CountDownLatch(1)
                val latch = CountDownLatch(3)
                val tok = Any()
                h.post {
                    gateEntered.countDown()
                    releaseGate.await(3, TimeUnit.SECONDS)
                }
                assertTrue(gateEntered.await(3, TimeUnit.SECONDS))
                val cancelledTask = Runnable { order.add("bad") }
                h.postDelayed(cancelledTask, tok, 10L)
                h.removeCallbacks(cancelledTask, tok)
                h.postDelayed({ order.add("later"); latch.countDown() }, 40L)
                h.postAtFrontOfQueue { order.add("front"); latch.countDown() }
                h.postDelayed({ order.add("after_cancel_window"); latch.countDown() }, 80L)
                releaseGate.countDown()
                assertTrue(latch.await(3, TimeUnit.SECONDS))
                assertEquals(listOf("front", "later", "after_cancel_window"), order.toList())
                h.postDelayed({ error("should be discarded by quit()") }, 500L)
                assertTrue(ht.quit())
                ht.join(2_000L)
                assertFalse(ht.isAlive)
            } finally {
                if (ht.isAlive) ht.quit()
            }
            assertThrows(RuntimeException::class.java) { Handler() }
            assertNull(Looper.myLooper())

            // Bitmap IntBuffer LE + copy RGB_565 pixel fidelity + Uri.Builder + StaticLayout ALIGN_OPPOSITE/negative width + Archive free.
            val b = Bitmap.createBitmap(intArrayOf(0xFF112233.toInt()), 1, 1, Bitmap.Config.ARGB_8888)
            val leBuf: IntBuffer = ByteBuffer.allocate(4).order(ByteOrder.LITTLE_ENDIAN).asIntBuffer()
            b.copyPixelsToBuffer(leBuf)
            assertEquals(0xFF332211.toInt(), leBuf.get(0))
            val c565 = b.copy(Bitmap.Config.RGB_565, true)
            assertEquals(Bitmap.Config.RGB_565, c565.config)
            assertEquals(0xFF, android.graphics.Color.alpha(c565.getPixel(0, 0)))

            val built = Uri.Builder().scheme("https").authority("a.test").appendPath("x y").appendQueryParameter("q", "1").clearQuery().appendQueryParameter("k", "v").fragment("f").build()
            assertEquals("https://a.test/x%20y?k=v#f", built.toString())

            val tp = TextPaint().apply { textSize = 14f; textAlign = Paint.Align.RIGHT }
            val sl = StaticLayout.Builder.obtain("a\n\nb", 0, 4, tp, -10).setAlignment(Layout.Alignment.ALIGN_OPPOSITE).build()
            assertTrue(sl.lineCount >= 3)
            sl.draw(Canvas(Bitmap.createBitmap(20, 40, Bitmap.Config.ARGB_8888)))
            assertEquals(Paint.Align.RIGHT, tp.textAlign)

            val arc = Archive.readNew()
            Archive.readFree(arc)
            assertThrows(IllegalStateException::class.java) { Archive.readNextHeader(arc) }
        } finally {
            Context.setDataDir(prevDir)
            if (existing != null) dir.deleteRecursively() else dir.deleteOnExit()
        }
    }
}
