package eu.kanade.tachiyomi.network

import okhttp3.Cookie
import okhttp3.Dns
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.Interceptor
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
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import uy.kohesive.injekt.Injekt
import uy.kohesive.injekt.api.addSingleton
import uy.kohesive.injekt.api.get
import java.io.ByteArrayOutputStream
import java.io.File
import java.net.InetAddress
import java.nio.file.Files
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

class NetworkShimsTest {
    private fun fakeDnsResponse(qtype: Int, ip: ByteArray, ttl: Int, rcode: Int = 0): ByteArray {
        val out = ByteArrayOutputStream()
        // ID=0, QR=1 + rcode, QDCOUNT=1, ANCOUNT=1
        out.write(byteArrayOf(0, 0, 0x81.toByte(), rcode.toByte(), 0, 1, 0, 1, 0, 0, 0, 0))
        // Question: a.test IN qtype
        out.write(byteArrayOf(1, 'a'.code.toByte(), 4, 't'.code.toByte(), 'e'.code.toByte(), 's'.code.toByte(), 't'.code.toByte(), 0))
        out.write(byteArrayOf(0, qtype.toByte(), 0, 1))
        // Answer: compression pointer to offset 12 (0xC00C)
        out.write(byteArrayOf(0xC0.toByte(), 0x0C, 0, qtype.toByte(), 0, 1))
        out.write(byteArrayOf((ttl ushr 24).toByte(), (ttl ushr 16).toByte(), (ttl ushr 8).toByte(), ttl.toByte()))
        out.write(byteArrayOf(0, ip.size.toByte()))
        out.write(ip)
        return out.toByteArray()
    }

    @Test
    fun dohEncodesParsesCachesAndBypassesLocalHosts() {
        val wireA = DynamicDohDns.encodeDnsQuery("mangadex.org", 1)!!
        assertEquals(0, wireA[0].toInt())
        assertEquals(1, wireA[5].toInt())
        assertEquals(1, wireA[wireA.size - 3].toInt())

        val parsedLow = DynamicDohDns.parseDnsResponse(fakeDnsResponse(1, byteArrayOf(1, 2, 3, 4), ttl = 5))!!
        assertEquals(listOf(InetAddress.getByName("1.2.3.4")), parsedLow.first)
        assertEquals(30, parsedLow.second)

        val parsedV6 = DynamicDohDns.parseDnsResponse(
            fakeDnsResponse(28, InetAddress.getByName("2001:db8::1").address, ttl = 99999),
        )!!
        assertEquals(listOf(InetAddress.getByName("2001:db8::1")), parsedV6.first)
        assertEquals(3600, parsedV6.second)
        assertNull(DynamicDohDns.parseDnsResponse(fakeDnsResponse(1, byteArrayOf(1, 2, 3, 4), ttl = 60, rcode = 3)))

        assertTrue(DynamicDohDns.shouldBypassDoh("127.0.0.1"))
        assertTrue(DynamicDohDns.shouldBypassDoh("127.1"))
        assertTrue(DynamicDohDns.shouldBypassDoh("192.168.1.5"))
        assertTrue(DynamicDohDns.shouldBypassDoh("[::1]"))
        assertTrue(DynamicDohDns.shouldBypassDoh("fe80::1"))
        assertTrue(DynamicDohDns.shouldBypassDoh("localhost"))
        assertTrue(DynamicDohDns.shouldBypassDoh("printer.local"))
        assertTrue(DynamicDohDns.shouldBypassDoh("api.internal"))
        assertTrue(DynamicDohDns.shouldBypassDoh("box.lan"))
        assertTrue(DynamicDohDns.shouldBypassDoh("intranet"))
        assertFalse(DynamicDohDns.shouldBypassDoh("mangadex.org"))
        assertNotNull(DynamicDohDns.encodeDnsQuery("bücher.example", 1))
        assertEquals("https://dns.google/dns-query", DynamicDohDns.normalizeEndpoint("https://dns.google/resolve"))

        val calls = AtomicInteger(0)
        val clock = AtomicLong(1_000_000L)
        val client = OkHttpClient.Builder()
            .addInterceptor { chain ->
                val req = chain.request()
                val n = calls.incrementAndGet()
                val isJson = req.header("Accept") == "application/dns-json"
                if (isJson) {
                    val isNx = req.url.queryParameter("name") == "nx.test"
                    val isV6 = req.url.queryParameter("type") == "AAAA"
                    val json = when {
                        isNx -> """{"Status":3}"""
                        isV6 -> """{"Status":0,"Answer":[{"type":28,"data":"2001:db8::2","TTL":60}]}"""
                        else -> """{"Status":0,"Answer":[{"type":1,"data":"12345","TTL":5},{"type":1,"data":"5.6.7.8","TTL":60}]}"""
                    }
                    Response.Builder()
                        .request(req)
                        .protocol(Protocol.HTTP_1_1)
                        .code(200)
                        .message("OK")
                        .body(json.toResponseBody("application/dns-json".toMediaType()))
                        .build()
                } else {
                    assertEquals("POST", req.method)
                    assertTrue(req.url.toString().startsWith("https://dns.google/dns-query") || req.url.toString().startsWith("https://cf.test/dns-query"))
                    val body = if (n % 2 == 1) fakeDnsResponse(1, byteArrayOf(1, 2, 3, 4), 60)
                    else fakeDnsResponse(28, InetAddress.getByName("2001:db8::1").address, 60)
                    Response.Builder()
                        .request(req)
                        .protocol(Protocol.HTTP_1_1)
                        .code(200)
                        .message("OK")
                        .body(body.toResponseBody("application/dns-message".toMediaType()))
                        .build()
                }
            }
            .build()
        val fallbackCalls = AtomicInteger(0)
        val sys = Dns {
            fallbackCalls.incrementAndGet()
            listOf(InetAddress.getByName("9.9.9.9"))
        }
        val doh = DynamicDohDns(client, sys, clock::get)
        doh.endpoint = "https://dns.google/resolve"

        val first = doh.lookup("a.test")
        assertEquals(listOf(InetAddress.getByName("1.2.3.4"), InetAddress.getByName("2001:db8::1")), first)
        assertEquals(2, calls.get())
        // Cached hit
        assertEquals(first, doh.lookup("a.test"))
        assertEquals(2, calls.get())
        // IP literal bypasses DoH
        assertEquals(1, doh.lookup("192.168.0.10").size)
        assertEquals(1, fallbackCalls.get())
        assertEquals(2, calls.get())
        // Endpoint change clears cache and uses JSON fallback on custom /resolve
        doh.endpoint = "https://custom.test/resolve"
        val jsonAddrs = doh.lookup("a.test")
        assertEquals(listOf(InetAddress.getByName("5.6.7.8"), InetAddress.getByName("2001:db8::2")), jsonAddrs)
        assertEquals(4, calls.get())
        // Expired cache re-queries
        clock.addAndGet(61_000L)
        doh.lookup("a.test")
        assertEquals(6, calls.get())
        // NXDOMAIN is negative-cached and does NOT fall back to plaintext systemDns.
        val beforeSys = fallbackCalls.get()
        assertTrue(doh.lookup("nx.test").isEmpty())
        assertEquals(8, calls.get())
        assertTrue(doh.lookup("nx.test").isEmpty())
        assertEquals(8, calls.get())
        assertEquals(beforeSys, fallbackCalls.get())
    }

    private fun res(
        code: Int,
        server: String? = null,
        contentType: String? = "text/html; charset=utf-8",
        cfMitigated: String? = null,
        body: String = "",
    ): Response {
        val req = Request.Builder().url("https://example.com/").build()
        val b = Response.Builder().request(req).protocol(Protocol.HTTP_1_1).code(code).message("")
        if (server != null) b.header("Server", server)
        if (contentType != null) b.header("Content-Type", contentType)
        if (cfMitigated != null) b.header("Cf-Mitigated", cfMitigated)
        return b.body(body.toResponseBody(contentType?.toMediaType())).build()
    }

    @Test
    fun cloudflareAndDdosGuardDetectionIsCaseInsensitiveAndChecksBody() {
        assertTrue(CloudflareInterceptor.isChallengeResponse(res(403, server = "Cloudflare", cfMitigated = "Challenge")))
        assertTrue(CloudflareInterceptor.isChallengeResponse(res(429, server = "CLOUDFLARE", body = "<html><title>Just a moment...</title></html>")))
        assertTrue(CloudflareInterceptor.isChallengeResponse(res(520, server = "cloudflare", body = "<script>window._cf_chl_opt={};</script>")))
        assertTrue(CloudflareInterceptor.isChallengeResponse(res(503, server = "DDoS-Guard", body = "<html>Checking your browser __ddg</html>")))
        assertFalse(CloudflareInterceptor.isChallengeResponse(res(503, server = "DDoS-Guard", body = "<html><body>Site maintenance by DDoS-Guard</body></html>")))
        assertTrue(CloudflareInterceptor.isChallengeResponse(res(403, server = "nginx", body = "<div class='cf-turnstile'></div>")))
        // Normal JSON 429 or Cloudflare 522 outage page should not trigger captcha loop.
        assertFalse(CloudflareInterceptor.isChallengeResponse(res(429, server = "cloudflare", contentType = "application/json", body = """{"error":"rate limit"}""")))
        assertFalse(CloudflareInterceptor.isChallengeResponse(res(522, server = "cloudflare", body = "<html><body>Connection timed out</body></html>")))
        assertFalse(CloudflareInterceptor.isChallengeResponse(res(200, server = "cloudflare", body = "<html>_cf_chl_opt</html>")))
    }

    @Test
    fun hostCookieJarPersistsSessionCookiesDistinguishesHostOnlyAndSkipsBadCookies() {
        val dir = Files.createTempDirectory("jar-test").toFile()
        try {
            val file = File(dir, "cookies.txt")
            val jar = HostCookieJar(file, flushDelayMs = 5_000L)
            val url = "https://example.com/manga".toHttpUrl()
            jar.add(
                url,
                listOf(
                    "not a valid cookie",
                    "sess=abc; Path=/; HttpOnly", // session cookie (persistent = false)
                    "host=1; Path=/",
                    "dom=2; Path=/; Domain=example.com",
                ),
            )
            // Add same cookie name/domain/path with hostOnly=false vs hostOnly=true
            jar.add(url, listOf("dup=host; Path=/", "dup=domain; Path=/; Domain=example.com"))
            jar.flush()
            assertTrue(file.exists())

            val reloaded = HostCookieJar(file, flushDelayMs = 0L)
            val loaded = reloaded.loadForRequest(url)
            assertTrue(loaded.any { it.name == "sess" && it.value == "abc" && !it.persistent })
            assertEquals(2, loaded.count { it.name == "dup" })
            assertTrue(loaded.any { it.name == "dup" && it.hostOnly && it.value == "host" })
            assertTrue(loaded.any { it.name == "dup" && !it.hostOnly && it.value == "domain" })
            val subLoaded = reloaded.loadForRequest("https://sub.example.com/manga".toHttpUrl())
            assertTrue(subLoaded.any { it.name == "dup" && it.value == "domain" })
            assertFalse(subLoaded.any { it.name == "dup" && it.value == "host" })

            reloaded.clear()
            assertFalse(file.exists())
            assertTrue(reloaded.loadForRequest(url).isEmpty())
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun userAgentOverridesNormalizeSanitizeAndPreserveSubdomainCdnUa() {
        val dir = Files.createTempDirectory("ua-test").toFile()
        try {
            val file = File(dir, "ua.txt")
            val ua = UserAgentOverrides(file)
            ua.set("EXAMPLE.COM.", "CustomSolver/1.0\r\n\tEvil\u00e9")
            assertEquals("CustomSolver/1.0Evil", ua.forHost("example.com"))
            assertEquals("CustomSolver/1.0Evil", ua.forHost("cdn.EXAMPLE.com"))
            assertEquals(0, dir.listFiles()?.count { it.name.endsWith(".tmp") } ?: 0)

            val reloaded = UserAgentOverrides(file)
            assertEquals("CustomSolver/1.0Evil", reloaded.forHost("example.com"))

            val client = OkHttpClient.Builder()
                .addInterceptor(reloaded)
                .addInterceptor(
                    Interceptor { chain ->
                        Response.Builder()
                            .request(chain.request())
                            .protocol(Protocol.HTTP_1_1)
                            .code(200)
                            .message("OK")
                            .body("".toResponseBody())
                            .build()
                    },
                )
                .build()

            // Exact host always uses solved UA (even if extension set a custom UA).
            client.newCall(Request.Builder().url("https://example.com/").header("User-Agent", "ExtUA/1").build()).execute().use { exact ->
                assertEquals("CustomSolver/1.0Evil", exact.request.header("User-Agent"))
            }
            // Subdomain with default UA adopts solved UA.
            client.newCall(Request.Builder().url("https://cdn.example.com/").header("User-Agent", NetworkHelper.USER_AGENT).build()).execute().use { subDefault ->
                assertEquals("CustomSolver/1.0Evil", subDefault.request.header("User-Agent"))
            }
            // Subdomain with explicit extension CDN UA is preserved.
            client.newCall(Request.Builder().url("https://cdn.example.com/").header("User-Agent", "CdnSpecial/9").build()).execute().use { subCustom ->
                assertEquals("CdnSpecial/9", subCustom.request.header("User-Agent"))
            }

            reloaded.clear()
            assertFalse(reloaded.forHost("example.com") != null)
            assertFalse(file.exists())
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun loopbackCheckRejectsSpoofedSubdomainAndIpv6CanonicalizerIsStrict() {
        assertTrue(DynamicDohDns.isLoopbackHost("localhost"))
        assertTrue(DynamicDohDns.isLoopbackHost("127.0.0.1"))
        assertTrue(DynamicDohDns.isLoopbackHost("[::1]"))
        assertFalse(DynamicDohDns.isLoopbackHost("127.example.com"))
        assertEquals("::1", DynamicDohDns.canonicalIpv6Literal("0:0:0:0:0:0:0:1"))
        assertNull(DynamicDohDns.canonicalIpv6Literal("abcd::1::2"))
        assertNull(DynamicDohDns.canonicalIpv6Literal("127.0.0.1"))
    }

    @Test
    fun clientHintsAlignWithOverriddenUserAgentAndDropForFirefox() {
        val b1 = Request.Builder()
            .url("https://example.com/")
            .header("Sec-CH-UA", "\"Chromium\";v=\"130\", \"Google Chrome\";v=\"130\", \"Not.A/Brand\";v=\"99\"")
            .header("Sec-CH-UA-Platform", "\"Linux\"")
            .header("Sec-CH-UA-Mobile", "?1")
        val req1 = b1.build()
        val mut1 = req1.newBuilder()
        assertTrue(
            UserAgentOverrides.alignClientHints(
                mut1,
                req1,
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36",
            ),
        )
        val out1 = mut1.build()
        assertEquals("\"Chromium\";v=\"145\", \"Google Chrome\";v=\"145\", \"Not.A/Brand\";v=\"99\"", out1.header("Sec-CH-UA"))
        assertEquals("\"Windows\"", out1.header("Sec-CH-UA-Platform"))
        assertEquals("?0", out1.header("Sec-CH-UA-Mobile"))

        val mut2 = req1.newBuilder()
        assertTrue(UserAgentOverrides.alignClientHints(mut2, req1, "Mozilla/5.0 Firefox/140.0"))
        val out2 = mut2.build()
        assertNull(out2.header("Sec-CH-UA"))
        assertNull(out2.header("Sec-CH-UA-Platform"))
        assertNull(out2.header("Sec-CH-UA-Mobile"))

        // Edge UA with differing Chrome/Edg majors + high-entropy hints must pick Edg/ and drop stale high-entropy headers.
        val edgeReq = Request.Builder()
            .url("https://example.com/")
            .header("Sec-CH-UA", "\"Chromium\";v=\"130\", \"Google Chrome\";v=\"130\", \"Not.A/Brand\";v=\"99\"")
            .header("Sec-CH-UA-Full-Version-List", "\"130.0.0.0\"")
            .header("Sec-CH-UA-Arch", "\"x86\"")
            .build()
        val edgeMut = edgeReq.newBuilder()
        assertTrue(
            UserAgentOverrides.alignClientHints(
                edgeMut,
                edgeReq,
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/142.0.0.0 Safari/537.36 Edg/143.0.0.0",
            ),
        )
        val edgeOut = edgeMut.build()
        assertEquals("\"Chromium\";v=\"143\", \"Microsoft Edge\";v=\"143\", \"Not.A/Brand\";v=\"99\"", edgeOut.header("Sec-CH-UA"))
        assertNull(edgeOut.header("Sec-CH-UA-Full-Version-List"))
        assertNull(edgeOut.header("Sec-CH-UA-Arch"))
    }

    @Test
    fun cookieManagerRemovesSessionAndAllCookies() {
        val dir = Files.createTempDirectory("cm-test").toFile()
        val prevDir = android.content.Context().dataDir
        val existing = runCatching { Injekt.get<NetworkHelper>() }.getOrNull()
        val helper = existing ?: run {
            android.content.Context.setDataDir(dir)
            NetworkHelper(android.app.Application()).also { h -> Injekt.addSingleton(h) }
        }
        val cm = android.webkit.CookieManager.getInstance()
        try {
            helper.cookieJar.clear()
            assertFalse(cm.hasCookies())
            cm.setCookie("https://example.com/", "sess=1; Path=/")
            cm.setCookie("https://example.com/", "perm=2; Path=/; Max-Age=3600")
            assertTrue(cm.hasCookies())
            var sessRemoved = false
            cm.removeSessionCookies { sessRemoved = it }
            assertTrue(sessRemoved)
            assertEquals("perm=2", cm.getCookie("https://example.com/"))
            var allRemoved = false
            cm.removeAllCookies { allRemoved = it }
            assertTrue(allRemoved)
            assertFalse(cm.hasCookies())
            assertNull(cm.getCookie("https://example.com/"))
        } finally {
            helper.cookieJar.clear()
            android.content.Context.setDataDir(prevDir)
            if (existing != null) dir.deleteRecursively() else dir.deleteOnExit()
        }
    }
}
