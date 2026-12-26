package yomi.host

import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import java.text.ParsePosition
import java.text.SimpleDateFormat
import java.time.LocalDate
import java.time.LocalDateTime
import java.time.Month
import java.time.format.DateTimeFormatter
import java.time.format.DateTimeParseException
import java.util.Calendar
import java.util.Locale
import java.util.TimeZone

/**
 * Verifies date-parsing behavior under JDK 25 LTS CLDR data across US, ENGLISH, and UK locales.
 * JDK 23+ completely removed the legacy COMPAT locale provider, so extension date parsers
 * must handle CLDR's Sep/Sept abbreviations and ASCII space vs U+202F narrow no-break space before AM/PM.
 */
class CldrDateParsingTest {
    private val utc = TimeZone.getTimeZone("UTC")

    private fun parseMonth(pattern: String, input: String, locale: Locale): Int? {
        val sdf = SimpleDateFormat(pattern, locale).apply {
            isLenient = false
            timeZone = utc
        }
        val pos = ParsePosition(0)
        val date = sdf.parse(input, pos) ?: return null
        if (pos.index != input.length) return null
        return Calendar.getInstance(utc).apply { time = date }.get(Calendar.MONTH)
    }

    /** Normalizes Unicode narrow no-break spaces (U+202F) and NBSP (U+00A0) to ASCII space. */
    private fun normalizeSpaces(s: String): String =
        s.replace('\u202F', ' ').replace('\u00A0', ' ')

    @Test
    fun sepAndSeptParsingAcrossUsEnglishAndUkLocales() {
        val sepDate = LocalDate.of(2026, Month.SEPTEMBER, 15)
        val formattedUs = DateTimeFormatter.ofPattern("MMM d, yyyy", Locale.US).format(sepDate)
        val formattedEn = DateTimeFormatter.ofPattern("MMM d, yyyy", Locale.ENGLISH).format(sepDate)
        val formattedUk = DateTimeFormatter.ofPattern("MMM d, yyyy", Locale.UK).format(sepDate)

        // All three locales must round-trip their own CLDR month formatting cleanly.
        assertEquals(sepDate, LocalDate.parse(formattedUs, DateTimeFormatter.ofPattern("MMM d, yyyy", Locale.US)))
        assertEquals(sepDate, LocalDate.parse(formattedEn, DateTimeFormatter.ofPattern("MMM d, yyyy", Locale.ENGLISH)))
        assertEquals(sepDate, LocalDate.parse(formattedUk, DateTimeFormatter.ofPattern("MMM d, yyyy", Locale.UK)))

        // Document & assert CLDR distinction on JDK 25: US/ENGLISH format "Sep", UK formats "Sept".
        assertTrue(formattedUs.startsWith("Sep "), "US should format 'Sep', got '$formattedUs'")
        assertTrue(formattedEn.startsWith("Sep "), "ENGLISH should format 'Sep', got '$formattedEn'")
        assertTrue(formattedUk.startsWith("Sept "), "UK should format 'Sept' under CLDR, got '$formattedUk'")

        // Parsing "Sep 15, 2026" fails on Locale.UK and "Sept 15, 2026" fails on US/ENGLISH under strict CLDR.
        assertEquals(Calendar.SEPTEMBER, parseMonth("MMM d, yyyy", "Sep 15, 2026", Locale.US))
        assertEquals(Calendar.SEPTEMBER, parseMonth("MMM d, yyyy", "Sep 15, 2026", Locale.ENGLISH))
        assertEquals(null, parseMonth("MMM d, yyyy", "Sep 15, 2026", Locale.UK))
        assertEquals(Calendar.SEPTEMBER, parseMonth("MMM d, yyyy", "Sept 15, 2026", Locale.UK))
        assertEquals(null, parseMonth("MMM d, yyyy", "Sept 15, 2026", Locale.US))
        assertEquals(null, parseMonth("MMM d, yyyy", "Sept 15, 2026", Locale.ENGLISH))

        // Verify fallback helper parses both "Sep" and "Sept" regardless of caller locale.
        for (input in listOf("Sep 15, 2026", "Sept 15, 2026")) {
            val parsed = listOf(Locale.US, Locale.ENGLISH, Locale.UK)
                .firstNotNullOfOrNull { loc -> parseMonth("MMM d, yyyy", input, loc) }
            assertEquals(Calendar.SEPTEMBER, parsed, "failed to parse '$input'")
        }
    }

    @Test
    fun amPmAsciiSpaceVsNarrowNoBreakSpaceUnderJdk25Cldr() {
        val dt = LocalDateTime.of(2026, Month.JANUARY, 5, 14, 30)
        val asciiSample = "Jan 5, 2026 2:30 PM"
        val nnbspSample = "Jan 5, 2026 2:30\u202FPM"

        // DateTimeFormatter with Locale.US accepts ASCII space and formats with ASCII space for explicit patterns.
        val dtfUs = DateTimeFormatter.ofPattern("MMM d, yyyy h:mm a", Locale.US)
        assertEquals(dt, LocalDateTime.parse(asciiSample, dtfUs))
        // Explicit pattern in SimpleDateFormat also accepts ASCII space across US/ENGLISH/UK.
        for (loc in listOf(Locale.US, Locale.ENGLISH, Locale.UK)) {
            val sdf = SimpleDateFormat("MMM d, yyyy h:mm a", loc).apply {
                isLenient = false
                timeZone = utc
            }
            val pos = ParsePosition(0)
            val parsed = sdf.parse(asciiSample, pos)
            assertTrue(parsed != null && pos.index == asciiSample.length, "failed ASCII AM/PM parse for $loc")
        }

        // JDK 25 CLDR localized short/medium en_US time formatting emits U+202F narrow no-break space before AM/PM.
        val localizedShort = DateTimeFormatter.ofLocalizedTime(java.time.format.FormatStyle.SHORT)
            .withLocale(Locale.US)
            .format(dt.toLocalTime())
        val localizedMed = DateTimeFormatter.ofLocalizedTime(java.time.format.FormatStyle.MEDIUM)
            .withLocale(Locale.US)
            .format(dt.toLocalTime())
        assertTrue(localizedShort.contains('\u202F'), "expected U+202F in JDK 25 CLDR en_US SHORT time: '$localizedShort'")
        assertTrue(localizedMed.contains('\u202F'), "expected U+202F in JDK 25 CLDR en_US MEDIUM time: '$localizedMed'")

        // Explicit ASCII-space DateTimeFormatter pattern rejects raw U+202F unless spaces are normalized first.
        val rawRejected = try {
            LocalDateTime.parse(nnbspSample, dtfUs)
            false
        } catch (_: DateTimeParseException) {
            true
        }
        assertTrue(rawRejected, "explicit ASCII-space pattern should reject U+202F")
        assertEquals(dt, LocalDateTime.parse(normalizeSpaces(nnbspSample), dtfUs))
        assertEquals(dt, LocalDateTime.parse(normalizeSpaces(localizedShort).let { "Jan 5, 2026 $it" }, dtfUs))

        // SimpleDateFormat with explicit ASCII space also rejects raw U+202F until normalized across US/ENGLISH/UK.
        for (loc in listOf(Locale.US, Locale.ENGLISH, Locale.UK)) {
            val sdf = SimpleDateFormat("MMM d, yyyy h:mm a", loc).apply {
                isLenient = false
                timeZone = utc
            }
            assertEquals(null, sdf.parse(nnbspSample, ParsePosition(0)), "expected strict SimpleDateFormat to reject U+202F for $loc")
            val norm = normalizeSpaces(nnbspSample)
            val pos = ParsePosition(0)
            val parsed = sdf.parse(norm, pos)
            assertTrue(parsed != null && pos.index == norm.length, "failed normalized AM/PM parse for $loc")
        }

        // Locale.UK CLDR accepts lowercase "pm" / uppercase "PM" with SimpleDateFormat (case-insensitive) when normalized.
        val ukSdf = SimpleDateFormat("MMM d, yyyy h:mm a", Locale.UK).apply {
            isLenient = false
            timeZone = utc
        }
        val pmPos = ParsePosition(0)
        val pmParsed = ukSdf.parse("Jan 5, 2026 2:30 pm", pmPos)
        assertTrue(pmParsed != null && pmPos.index == "Jan 5, 2026 2:30 pm".length)
        val upperPos = ParsePosition(0)
        val upperParsed = ukSdf.parse("Jan 5, 2026 2:30 PM", upperPos)
        assertTrue(upperParsed != null && upperPos.index == "Jan 5, 2026 2:30 PM".length)
        assertFalse(ukSdf.format(pmParsed).isEmpty())
    }

    @Test
    fun compatLocaleProviderIsAbsentOnJdk25() {
        val major = Runtime.version().feature()
        assertTrue(major >= 25, "expected JDK 25+ test runtime, got $major")
        // COMPAT was removed in JDK 23; verify CLDR Sept formatting is active unconditionally.
        val ukSep = DateTimeFormatter.ofPattern("MMM", Locale.UK).format(LocalDate.of(2026, 9, 1))
        assertEquals("Sept", ukSep)
    }
}
