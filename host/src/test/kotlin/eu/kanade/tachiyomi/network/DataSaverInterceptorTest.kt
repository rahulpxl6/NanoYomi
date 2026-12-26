package eu.kanade.tachiyomi.network

import okhttp3.Request
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertNotNull
import org.junit.jupiter.api.Assertions.assertNull
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test

class DataSaverInterceptorTest {
    private fun imgReq(url: String): Request = Request.Builder()
        .url(url)
        .header("Cookie", "sid=secret")
        .header("Authorization", "Bearer tok123")
        .header("Proxy-Authorization", "Basic pauth")
        .header("Referer", "https://origin.example/ch/1")
        .header("X-Keep", "yes")
        .build()

    @Test
    fun stripsSensitiveHeadersForHttpsAndOptInHttpThirdPartyProxies() {
        val ds = DataSaverInterceptor().apply {
            enabled = true
            quality = 70
            proxyPrefix = "https://proxy.example/img"
        }
        val httpsNext = ds.buildProxyRequest(imgReq("https://origin.example/p.webp"))
        assertNotNull(httpsNext)
        assertTrue(httpsNext!!.url.toString().startsWith("https://proxy.example/img?url="))
        assertNull(httpsNext.header("Cookie"))
        assertNull(httpsNext.header("Authorization"))
        assertNull(httpsNext.header("Proxy-Authorization"))
        assertNull(httpsNext.header("Referer"))
        assertEquals("yes", httpsNext.header("X-Keep"))

        ds.proxyPrefix = "http://proxy.example/img"
        ds.allowHttpProxy = false
        assertNull(ds.buildProxyRequest(imgReq("https://origin.example/p.webp")))

        ds.allowHttpProxy = true
        val httpNext = ds.buildProxyRequest(imgReq("https://origin.example/p.webp"))
        assertNotNull(httpNext)
        assertNull(httpNext!!.header("Cookie"))
        assertNull(httpNext.header("Authorization"))
        assertNull(httpNext.header("Proxy-Authorization"))
        assertNull(httpNext.header("Referer"))
    }

    @Test
    fun rejectsMalformedOrNonHttpPrefixesAndLoopbackTargets() {
        val ds = DataSaverInterceptor().apply {
            enabled = true
            allowHttpProxy = true
        }
        for (bad in listOf("httpevil://proxy.example/", "httpfoo://x", "ftp://x", "javascript:alert(1)")) {
            ds.proxyPrefix = bad
            assertNull(ds.buildProxyRequest(imgReq("https://origin.example/p.jpg")), "accepted bad prefix: $bad")
        }
        ds.proxyPrefix = "https://proxy.example/img"
        assertNull(ds.buildProxyRequest(imgReq("http://127.0.0.1:8080/p.jpg")))
        assertNull(ds.buildProxyRequest(imgReq("http://localhost/p.png")))
        assertNull(ds.buildProxyRequest(imgReq("http://[::1]/p.png")))
        assertNotNull(ds.buildProxyRequest(imgReq("https://127.example.com/p.jpg")))
    }

    @Test
    fun supportsExtendedImageFormats() {
        val ds = DataSaverInterceptor().apply {
            enabled = true
            proxyPrefix = "https://proxy.example/img"
        }
        for (ext in listOf("avif", "jxl", "gif", "bmp", "JPG", "WEBP")) {
            assertNotNull(ds.buildProxyRequest(imgReq("https://origin.example/page.$ext")), "missed .$ext")
        }
        assertNull(ds.buildProxyRequest(imgReq("https://origin.example/chapter.html")))
    }
}
