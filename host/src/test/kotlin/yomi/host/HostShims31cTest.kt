package yomi.host

import android.app.Application
import android.content.Context
import android.webkit.JavascriptInterface
import android.webkit.ValueCallback
import android.webkit.WebView
import androidx.preference.ListPreference
import androidx.preference.Preference
import androidx.preference.PreferenceCategory
import androidx.preference.PreferenceScreen
import androidx.preference.SeekBarPreference
import androidx.preference.SwitchPreferenceCompat
import eu.kanade.tachiyomi.source.ConfigurableSource
import eu.kanade.tachiyomi.source.Source
import eu.kanade.tachiyomi.source.model.Filter
import eu.kanade.tachiyomi.source.model.FilterList
import eu.kanade.tachiyomi.source.model.Page
import eu.kanade.tachiyomi.source.model.SChapter
import eu.kanade.tachiyomi.source.model.SManga
import eu.kanade.tachiyomi.source.online.HttpSource
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import org.chromium.support_lib_glue.SupportLibReflectionUtil
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertNotEquals
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertThrows
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.PrintStream
import java.lang.reflect.InvocationHandler
import java.nio.file.Files
import java.util.Base64
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

class HostShims31cTest {
    private class DummyHttpSource : HttpSource() {
        override val name = "Dummy"
        override val baseUrl = "https://dummy.test"
        override val lang = "en"
        override val supportsLatest = false
        override suspend fun getPopularManga(page: Int) = TODO()
        override suspend fun getLatestUpdates(page: Int) = TODO()
        override suspend fun getSearchManga(page: Int, query: String, filters: FilterList) = TODO()
        override suspend fun getMangaUpdate(manga: SManga, chapters: List<SChapter>, needsDetails: Boolean, needsChapters: Boolean) = TODO()
        override suspend fun getPageList(chapter: SChapter) = TODO()
        override fun getMangaUrl(manga: SManga) = baseUrl + manga.url
        override fun getChapterUrl(chapter: SChapter) = baseUrl + chapter.url
    }

    private fun captureProtocol(block: () -> Unit): List<String> {
        val buf = ByteArrayOutputStream()
        val prev = runCatching { Protocol.out }.getOrNull()
        Protocol.out = PrintStream(buf, true, Charsets.UTF_8)
        return try {
            block()
            buf.toString(Charsets.UTF_8).lines().filter { it.isNotBlank() }
        } finally {
            if (prev != null) Protocol.out = prev
        }
    }

    @Test
    fun httpSourceGuardsNullImageUrlAndEscapesStripDomain() {
        val src = DummyHttpSource()
        assertThrows(IllegalArgumentException::class.java) {
            src.hostImageRequest(Page(0, "https://dummy.test/p", null))
        }
        assertThrows(IllegalArgumentException::class.java) {
            src.hostImageRequest(Page(0, "https://dummy.test/p", "   "))
        }
        assertEquals("/a%20b/c%7Cd?q=1%262#top", src.stripDomain("https://dummy.test/a b/c|d?q=1%262#top"))
        assertEquals("/manga/[1]", src.stripDomain("https://dummy.test/manga/[1]"))
        assertEquals("/a/b", src.stripDomain("https://dummy.test\\a\\b"))
    }

    @Test
    fun filtersIgnoreJsonNullWrongTypesAndPreserveSortDefault() {
        val select = object : Filter.Select<String>("S", arrayOf("a", "b"), 1) {}
        val text = object : Filter.Text("T", "init") {}
        val check = object : Filter.CheckBox("C", true) {}
        val tri = object : Filter.TriState("Tri", 2) {}
        val sort = object : Filter.Sort("Sort", arrayOf("Date", "Name"), Filter.Sort.Selection(1, false)) {}
        val group = object : Filter.Group<Filter<*>>("G", listOf(object : Filter.CheckBox("Inner", true) {})) {}
        val list = FilterList(select, text, check, tri, sort, group)

        list.applyJson(
            buildJsonArray {
                add(buildJsonObject { put("state", JsonNull) })
                add(buildJsonObject { put("state", buildJsonObject { put("bad", 1) }) })
                add(buildJsonObject { put("state", "notbool") })
                add(buildJsonObject { put("state", buildJsonArray {}) })
                add(buildJsonObject { put("state", JsonNull) })
                add(buildJsonObject { put("filters", buildJsonArray { add(JsonNull) }) })
            },
        )
        assertEquals(1, select.state)
        assertEquals("init", text.state)
        assertTrue(check.state)
        assertEquals(2, tri.state)
        assertEquals(Filter.Sort.Selection(1, false), sort.state)
        assertTrue((group.state[0] as Filter.CheckBox).state)

        // Missing ascending preserves previous direction.
        list.applyJson(
            buildJsonArray {
                add(buildJsonObject {})
                add(buildJsonObject {})
                add(buildJsonObject {})
                add(buildJsonObject {})
                add(buildJsonObject { put("state", buildJsonObject { put("index", 0) }) })
                add(buildJsonObject {})
            },
        )
        assertEquals(Filter.Sort.Selection(0, false), sort.state)
    }

    @Test
    fun settingsBuildOnceValidateListSeekBarCategoriesClickAndSummaryProvider() {
        val dir = Files.createTempDirectory("settings-31c").toFile()
        Context.setDataDir(dir)
        val builds = AtomicInteger(0)
        val clicks = AtomicInteger(0)
        val source = object : Source, ConfigurableSource {
            override val id = 777123L
            override val name = "Rich"
            override val supportsLatest = false
            override suspend fun getPopularManga(page: Int) = TODO()
            override suspend fun getLatestUpdates(page: Int) = TODO()
            override suspend fun getSearchManga(page: Int, query: String, filters: FilterList) = TODO()
            override suspend fun getMangaUpdate(manga: SManga, chapters: List<SChapter>, needsDetails: Boolean, needsChapters: Boolean) = TODO()
            override suspend fun getPageList(chapter: SChapter) = TODO()

            override fun setupPreferenceScreen(screen: PreferenceScreen) {
                builds.incrementAndGet()
                val cat = PreferenceCategory(screen.context).apply { title = "General" }
                screen.addPreference(cat)
                val list = ListPreference(screen.context).apply {
                    key = "lang"
                    title = "Lang"
                    entries = arrayOf("EN", "JA")
                    entryValues = arrayOf("en", "ja")
                    setDefaultValue("en")
                    setSummaryProvider { p -> "Selected: ${(p as ListPreference).value}" }
                }
                cat.addPreference(list)
                val seek = SeekBarPreference(screen.context).apply {
                    key = "quality"
                    title = "Quality"
                    min = 10
                    max = 100
                    seekBarIncrement = 5
                    setDefaultValue(50)
                }
                cat.addPreference(seek)
                val hiddenCat = PreferenceCategory(screen.context).apply {
                    title = "Hidden"
                    isVisible = false
                }
                hiddenCat.addPreference(SwitchPreferenceCompat(screen.context).apply { key = "secret" })
                screen.addPreference(hiddenCat)
                val disabledCat = PreferenceCategory(screen.context).apply {
                    title = "Disabled"
                    isEnabled = false
                }
                disabledCat.addPreference(SwitchPreferenceCompat(screen.context).apply { key = "locked" })
                screen.addPreference(disabledCat)
                screen.addPreference(
                    Preference().apply {
                        key = "clear_cache"
                        title = "Clear"
                        setOnPreferenceClickListener {
                            clicks.incrementAndGet()
                            true
                        }
                    },
                )
            }
        }

        val items = settingsOf(source).jsonArray.map { it.jsonObject }
        assertTrue(items.none { it["key"]?.jsonPrimitive?.contentOrNull == "secret" })
        val langItem = items.first { it["key"]?.jsonPrimitive?.content == "lang" }
        assertEquals("General", langItem["category"]?.jsonPrimitive?.content)
        assertEquals("Selected: en", langItem["summary"]?.jsonPrimitive?.content)
        assertFalse(items.first { it["key"]?.jsonPrimitive?.content == "locked" }["enabled"]!!.jsonPrimitive.boolean)
        assertEquals("seekbar", items.first { it["key"]?.jsonPrimitive?.content == "quality" }["type"]?.jsonPrimitive?.content)
        assertTrue(items.first { it["key"]?.jsonPrimitive?.content == "clear_cache" }["clickable"]!!.jsonPrimitive.boolean)

        builds.set(0)
        assertThrows(IllegalArgumentException::class.java) { setSetting(source, "lang", JsonPrimitive("zz")) }
        assertEquals(1, builds.get())

        builds.set(0)
        val langRes = setSetting(source, "lang", JsonPrimitive("ja"))
        assertEquals(1, builds.get())
        assertFalse(langRes.jsonObject["enabled"]!!.jsonObject["locked"]!!.jsonPrimitive.boolean)
        assertEquals("Selected: ja", settingsOf(source).jsonArray.map { it.jsonObject }.first { it["key"]?.jsonPrimitive?.content == "lang" }["summary"]?.jsonPrimitive?.content)

        assertThrows(IllegalArgumentException::class.java) { setSetting(source, "quality", JsonPrimitive(5)) }
        setSetting(source, "quality", JsonPrimitive(85))
        assertEquals(85, settingsOf(source).jsonArray.map { it.jsonObject }.first { it["key"]?.jsonPrimitive?.content == "quality" }["value"]?.jsonPrimitive?.int)
        assertEquals(JsonPrimitive(false), setSetting(source, "locked", JsonPrimitive(true)))

        setSetting(source, "clear_cache", JsonNull)
        assertEquals(1, clicks.get())
        dir.deleteRecursively()
    }

    @Test
    fun webViewsOriginMatchDensityEvalHeadersAndBridgeWork() {
        assertTrue(WebViews.originMatches("HTTPS://EXAMPLE.COM/", "https://example.com:443"))
        assertTrue(WebViews.originMatches("http://example.com:80", "http://example.com/"))
        assertFalse(WebViews.originMatches("https://example.com:8443", "https://example.com"))
        assertTrue(WebViews.originMatches("https://*.example.com/", "https://sub.example.com:443"))
        assertFalse(WebViews.originMatches("https://*.example.com:8443", "https://sub.example.com:9000"))
        assertFalse(WebViews.originMatches("https://[::1]", "https://[::1]evil.com"))
        assertFalse(WebViews.originMatches("https://example.com", "https://evil.com@example.com"))
        assertTrue(WebViews.originMatches("https://[2001:0db8::1]", "https://[2001:db8::1]:443"))
        assertFalse(WebViews.originMatches("https://example.com:99999", "https://example.com:99999"))
        assertFalse(WebViews.originMatches("https://*.com", "https://example.com"))

        val headers = WebViews.mergeInterceptHeaders(linkedMapOf("content-type" to "", "Content-Type" to "image/png", "X-A" to "1"), "image/webp")
        assertEquals(2, headers.size)
        assertEquals("image/png", headers["Content-Type"])

        val cbValues = java.util.Collections.synchronizedList(mutableListOf<String>())
        val cbLatch = CountDownLatch(2)
        val sent = captureProtocol {
            val view = WebView(Application())
            val prevDensity = view.resources.displayMetrics.density
            try {
                view.resources.displayMetrics.density = 0f
                assertTrue(WebViews.cssWidth(view) > 0)
                assertTrue(WebViews.cssHeight(view) > 0)
                val ev = android.view.MotionEvent.obtain(0L, 0L, android.view.MotionEvent.ACTION_DOWN, 10f, 20f, 0)
                assertTrue(view.dispatchTouchEvent(ev))

                val encoded = Base64.getEncoder().encodeToString("<b>hi</b>".toByteArray())
                view.loadData(encoded, "text/html", "base64")
                val latin1 = Base64.getEncoder().encodeToString(byteArrayOf(0xE9.toByte()))
                view.loadData(latin1, "text/html; charset=ISO-8859-1", "base64")
                view.loadData("<script>x</script>", "text/plain", "utf-8")

                val cbEmpty = WebViews.callback(ValueCallback { cbValues.add(it); cbLatch.countDown() })
                val cbNull = WebViews.callback(ValueCallback { cbValues.add(it); cbLatch.countDown() })
                WebViews.onEvent(buildJsonObject { put("wvEvent", "eval"); put("cb", cbEmpty); put("value", "") })
                WebViews.onEvent(buildJsonObject { put("wvEvent", "eval"); put("cb", cbNull); put("value", JsonNull) })

                val glue = SupportLibReflectionUtil.createWebViewProviderFactory()
                val factory = java.lang.reflect.Proxy.newProxyInstance(
                    javaClass.classLoader,
                    arrayOf(GlueFactory::class.java),
                    glue,
                ) as GlueFactory
                val providerHandler = factory.createWebView(view)
                val provider = java.lang.reflect.Proxy.newProxyInstance(
                    javaClass.classLoader,
                    arrayOf(GlueProvider::class.java),
                    providerHandler,
                ) as GlueProvider
                provider.addWebMessageListener("msg", arrayOf("*"), InvocationHandler { _, _, _ -> null })
                provider.addWebMessageListener(null, null, null) // null-guarded
                provider.removeWebMessageListener(null) // null-guarded
                provider.removeWebMessageListener("msg")
                assertTrue(view.listeners.isEmpty())
                view.removeJavascriptInterface("unregistered") // must NOT emit removeInterface
                view.addJavascriptInterface(object {}, "bridge")
                view.removeJavascriptInterface("bridge")
                view.destroy()
                assertTrue(view.interfaces.isEmpty())
                assertTrue(view.listeners.isEmpty())
                assertNull(view.getWebChromeClient())
            } finally {
                view.resources.displayMetrics.density = prevDensity
            }
        }
        assertTrue(cbLatch.await(5, TimeUnit.SECONDS))
        assertEquals(listOf("", "null"), cbValues.toList())
        assertTrue(sent.any { it.contains(""""html":"<b>hi</b>"""") })
        assertTrue(sent.any { it.contains(""""html":"é"""") })
        assertTrue(sent.any { it.contains("&lt;script&gt;x&lt;/script&gt;") })
        assertTrue(sent.any { it.contains(""""wv":"removeInterface","view":""") && it.contains(""""name":"bridge"""") })
        assertFalse(sent.any { it.contains(""""name":"unregistered"""") })
        assertTrue(sent.any { it.contains(""""wv":"removeListener"""") })
    }

    private interface GlueFactory {
        fun createWebView(view: WebView): InvocationHandler
    }

    private interface GlueProvider {
        fun addWebMessageListener(name: String?, rules: Array<String>?, listener: InvocationHandler?)
        fun removeWebMessageListener(name: String?)
    }

    @Test
    fun bridgeOverloadSelectionNullHandlingDestroyedGuardAndSerialization() {
        val log = java.util.Collections.synchronizedList(mutableListOf<String>())
        val concurrent = AtomicInteger(0)
        val maxConcurrent = AtomicInteger(0)
        val bridge = object {
            @JavascriptInterface
            fun echo(x: String?) {
                log.add("str:${x ?: "NULL"}")
            }

            @JavascriptInterface
            fun echo(x: Int) {
                log.add("int:$x")
            }

            @JavascriptInterface
            fun echoLong(x: Long) {
                log.add("long:$x")
            }

            @JavascriptInterface
            fun slow(tag: String) {
                val c = concurrent.incrementAndGet()
                maxConcurrent.accumulateAndGet(c, ::maxOf)
                Thread.sleep(30)
                log.add(tag)
                concurrent.decrementAndGet()
            }
        }
        captureProtocol {
            val view = WebView(Application())
            view.addJavascriptInterface(bridge, "b")
            WebViews.callInterface(view, "b", "echo", listOf(JsonPrimitive(42)))
            WebViews.callInterface(view, "b", "echo", listOf(JsonPrimitive("hello")))
            WebViews.callInterface(view, "b", "echo", listOf(JsonNull))
            WebViews.callInterface(view, "b", "echoLong", listOf(JsonPrimitive(9007199254740993L)))

            val pool = Executors.newFixedThreadPool(3)
            val latch = CountDownLatch(3)
            try {
                repeat(3) { i ->
                    pool.submit {
                        WebViews.enqueueBridgeCall(view) {
                            WebViews.callInterface(view, "b", "slow", listOf(JsonPrimitive("s$i")))
                            latch.countDown()
                        }
                    }
                }
                assertTrue(latch.await(5, TimeUnit.SECONDS))
            } finally {
                pool.shutdownNow()
            }
            assertEquals(1, maxConcurrent.get())
            assertTrue(log.contains("int:42"))
            assertTrue(log.contains("str:hello"))
            assertTrue(log.contains("str:NULL"))
            assertTrue(log.contains("long:9007199254740993"))

            view.destroy()
            log.clear()
            WebViews.callInterface(view, "b", "echo", listOf(JsonPrimitive("after")))
            assertTrue(log.isEmpty())
        }
    }

    @Test
    fun filePreferencesAndContextHandleSetsOrderErrorsCollisionsAndReset() {
        val dir1 = Files.createTempDirectory("prefs-1").toFile()
        val dir2 = Files.createTempDirectory("prefs-2").toFile()
        try {
            Context.setDataDir(dir1)
            val ctx = Context()
            val p1 = ctx.getSharedPreferences("source_123", Context.MODE_PRIVATE)
            assertTrue(
                p1.edit()
                    .putString("a", "old")
                    .putString("b", "keep")
                    .putStringSet("empty_item", setOf(""))
                    .putStringSet("delim", setOf("x\u001fy", "p,1:q", ""))
                    .commit(),
            )
            assertTrue(
                p1.edit()
                    .putString("a", "new")
                    .remove("a") // clear -> removes -> puts: puts win per Android Editor contract
                    .clear()
                    .putString("c", "after_clear")
                    .commit(),
            )
            assertNull(p1.getString("b", null))
            assertEquals("after_clear", p1.getString("c", null))
            assertEquals(setOf(""), p1.edit().putStringSet("empty_item", setOf("")).let { it.commit(); p1.getStringSet("empty_item", emptySet()) })
            assertEquals(setOf("x\u001fy", "p,1:q", ""), p1.edit().putStringSet("delim", setOf("x\u001fy", "p,1:q", "")).let { it.commit(); p1.getStringSet("delim", emptySet()) })

            // Verify reload from disk + legacy S: + invalid charAt(1) + int overflow skipped.
            val rawFile = File(dir1, "prefs/source_123.properties")
            rawFile.appendText("\nbad=sXignored\noverflow=L:1,2147483647:abc\nlegacy=S:one\u001ftwo\n")
            Context.setDataDir(dir1) // resets PREFS cache and reloads from disk
            val reloaded = ctx.getSharedPreferences("source_123", Context.MODE_PRIVATE)
            assertEquals("after_clear", reloaded.getString("c", null))
            assertEquals(setOf(""), reloaded.getStringSet("empty_item", emptySet()))
            assertEquals(setOf("x\u001fy", "p,1:q", ""), reloaded.getStringSet("delim", emptySet()))
            assertNull(reloaded.getString("bad", null))
            assertNull(reloaded.getStringSet("overflow", null))
            assertEquals(setOf("one", "two"), reloaded.getStringSet("legacy", emptySet()))

            // setDataDir switches cleanly to dir2 (doesn't reuse dir1 instance).
            Context.setDataDir(dir2)
            val p2 = ctx.getSharedPreferences("source_123", Context.MODE_PRIVATE)
            assertNull(p2.getString("c", null))

            // Context.safe collision freedom + case/reserved/readable simple names.
            val safeMethod = Context::class.java.getDeclaredMethod("safe", String::class.java).apply { isAccessible = true }
            val safe = { s: String -> safeMethod.invoke(null, s) as String }
            assertEquals("source_12345", safe("source_12345"))
            assertNotEquals(safe("a/b"), safe("a:b"))
            assertNotEquals(safe("a/b"), safe("a_b"))
            assertNotEquals(safe("Foo"), safe("foo"))
            assertFalse(safe("CON").equals("con", ignoreCase = true))

            // commit() returns false and keeps in-memory state when save target is a directory.
            val blockingDir = File(dir2, "prefs/blocked.properties").apply { mkdirs() }
            val blockedPrefs = ctx.getSharedPreferences("blocked", Context.MODE_PRIVATE)
            assertFalse(blockedPrefs.edit().putString("k", "v").commit())
            assertNull(blockedPrefs.getString("k", null))
            assertTrue(blockingDir.isDirectory)
        } finally {
            dir1.deleteRecursively()
            dir2.deleteRecursively()
        }
    }
}
