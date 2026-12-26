package yomi.host

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertThrows
import org.junit.jupiter.api.Test
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder

class ManifestParserTest {
    @Test
    fun parsesTextXmlWithReorderedAttrsCommentsAndEntities() {
        val xml = """
            <?xml version="1.0" encoding="utf-8"?>
            <!-- android:name="tachiyomi.extension.class" android:value="evil.Spoof" -->
            <manifest xmlns:android="http://schemas.android.com/apk/res/android"
                android:versionName="1.6.4"
                package="eu.kanade.test">
                <application android:label="Tachiyomi: Cats &amp; Dogs">
                    <meta-data android:value="1.6" android:name="mihon.extension.lib.version" />
                    <meta-data android:value=".MainSource" android:name="tachiyomi.extension.class" />
                </application>
            </manifest>
        """.trimIndent().toByteArray(Charsets.UTF_8)

        val info = ManifestParser.parse(xml)
        assertEquals("eu.kanade.test", info.pkg)
        assertEquals("1.6.4", info.versionName)
        assertEquals("Tachiyomi: Cats & Dogs", info.label)
        assertEquals(".MainSource", info.entryClass)
        assertEquals("1.6", info.extLibVersion)
    }

    @Test
    fun rejectsXxeDoctype() {
        val xml = """
            <!DOCTYPE foo [<!ENTITY xxe SYSTEM "file:///etc/passwd">]>
            <manifest package="x">&xxe;</manifest>
        """.trimIndent().toByteArray(Charsets.UTF_8)
        assertThrows(Exception::class.java) {
            ManifestParser.parse(xml)
        }
    }

    @Test
    fun rejectsBinaryAxmlStringOffsetIntegerOverflow() {
        val poolSize = 28 + 4
        val pool = ByteBuffer.allocate(poolSize).order(ByteOrder.LITTLE_ENDIAN).apply {
            putShort(0x0001.toShort())
            putShort(28.toShort())
            putInt(poolSize)
            putInt(1) // stringCount
            putInt(0) // styleCount
            putInt(0) // flags
            putInt(poolSize) // stringsStart == chunkEnd
            putInt(0) // stylesStart
            putInt(0x7FFF_FFF0) // wraps negative if added to dataBase as 32-bit Int
        }.array()
        val axml = ByteBuffer.allocate(8 + pool.size).order(ByteOrder.LITTLE_ENDIAN).apply {
            putShort(0x0003.toShort())
            putShort(8.toShort())
            putInt(8 + pool.size)
            put(pool)
        }.array()
        val ex = assertThrows(IllegalArgumentException::class.java) {
            ManifestParser.parse(axml)
        }
        assertEquals("AXML string offset out of bounds", ex.message)
    }

    @Test
    fun parsesBinaryAxmlUtf16AndUtf8() {
        for (utf8 in listOf(false, true)) {
            val bytes = buildAxml(utf8)
            val info = ManifestParser.parse(bytes)
            assertEquals("com.axml.ext", info.pkg, "utf8=$utf8")
            assertEquals("2.3.1", info.versionName, "utf8=$utf8")
            assertEquals("AXML Demo", info.label, "utf8=$utf8")
            assertEquals(".AxmlSource", info.entryClass, "utf8=$utf8")
            assertEquals("1.6", info.extLibVersion, "utf8=$utf8")
        }
    }

    private fun buildAxml(utf8: Boolean): ByteArray {
        val strings = listOf(
            "http://schemas.android.com/apk/res/android",
            "manifest", "package", "com.axml.ext", "versionName", "2.3.1",
            "application", "label", "AXML Demo",
            "meta-data", "name", "value",
            "tachiyomi.extension.class", ".AxmlSource",
            "tachiyomi.extension.lib.version", "1.6",
        )
        fun idx(s: String) = strings.indexOf(s)
        val androidNs = idx("http://schemas.android.com/apk/res/android")

        val strData = ByteArrayOutputStream()
        val offsets = IntArray(strings.size)
        for ((i, s) in strings.withIndex()) {
            offsets[i] = strData.size()
            if (utf8) {
                val b = s.toByteArray(Charsets.UTF_8)
                strData.write(s.length)
                strData.write(b.size)
                strData.write(b)
                strData.write(0)
            } else {
                val b = s.toByteArray(Charsets.UTF_16LE)
                val len = ByteBuffer.allocate(2).order(ByteOrder.LITTLE_ENDIAN).putShort(s.length.toShort()).array()
                strData.write(len)
                strData.write(b)
                strData.write(byteArrayOf(0, 0))
            }
        }
        while (strData.size() % 4 != 0) strData.write(0)
        val poolHeaderSize = 28
        val stringsStart = poolHeaderSize + strings.size * 4
        val poolSize = stringsStart + strData.size()
        val pool = ByteBuffer.allocate(poolSize).order(ByteOrder.LITTLE_ENDIAN).apply {
            putShort(0x0001.toShort())
            putShort(poolHeaderSize.toShort())
            putInt(poolSize)
            putInt(strings.size)
            putInt(0)
            putInt(if (utf8) (1 shl 8) else 0)
            putInt(stringsStart)
            putInt(0)
            offsets.forEach { putInt(it) }
            put(strData.toByteArray())
        }.array()

        fun startElement(elem: String, attrs: List<Triple<Int, String, String>>): ByteArray {
            val chunkSize = 16 + 20 + attrs.size * 20
            return ByteBuffer.allocate(chunkSize).order(ByteOrder.LITTLE_ENDIAN).apply {
                putShort(0x0102.toShort())
                putShort(16.toShort())
                putInt(chunkSize)
                putInt(1); putInt(-1)
                putInt(-1)
                putInt(idx(elem))
                putShort(20.toShort())
                putShort(20.toShort())
                putShort(attrs.size.toShort())
                putShort(0); putShort(0); putShort(0)
                for ((ns, name, value) in attrs) {
                    putInt(ns)
                    putInt(idx(name))
                    putInt(idx(value))
                    putShort(8.toShort())
                    put(0)
                    put(0x03)
                    putInt(idx(value))
                }
            }.array()
        }

        val chunks = listOf(
            pool,
            startElement("manifest", listOf(Triple(-1, "package", "com.axml.ext"), Triple(androidNs, "versionName", "2.3.1"))),
            startElement("application", listOf(Triple(androidNs, "label", "AXML Demo"))),
            startElement("meta-data", listOf(Triple(androidNs, "value", ".AxmlSource"), Triple(androidNs, "name", "tachiyomi.extension.class"))),
            startElement("meta-data", listOf(Triple(androidNs, "value", "1.6"), Triple(androidNs, "name", "tachiyomi.extension.lib.version"))),
        )
        val total = 8 + chunks.sumOf { it.size }
        return ByteBuffer.allocate(total).order(ByteOrder.LITTLE_ENDIAN).apply {
            putShort(0x0003.toShort())
            putShort(8.toShort())
            putInt(total)
            chunks.forEach { put(it) }
        }.array()
    }
}
