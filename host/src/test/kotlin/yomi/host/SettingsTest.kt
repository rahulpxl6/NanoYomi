package yomi.host

import android.app.Application
import android.content.Context
import androidx.preference.PreferenceScreen
import androidx.preference.SwitchPreferenceCompat
import eu.kanade.tachiyomi.source.ConfigurableSource
import eu.kanade.tachiyomi.source.Source
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.jupiter.api.Assertions.assertFalse
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import java.nio.file.Files

class SettingsTest {
    /** Shaped like MangaFire, where "official" is only usable while "merge" is on. */
    private class Dependent : Source, ConfigurableSource {
        override val id = 90210L
        override val name = "Dependent"
        override val supportsLatest = false
        override suspend fun getPopularManga(page: Int) = TODO()
        override suspend fun getLatestUpdates(page: Int) = TODO()
        override suspend fun getSearchManga(page: Int, query: String, filters: eu.kanade.tachiyomi.source.model.FilterList) = TODO()
        override suspend fun getMangaUpdate(manga: eu.kanade.tachiyomi.source.model.SManga, chapters: List<eu.kanade.tachiyomi.source.model.SChapter>, needsDetails: Boolean, needsChapters: Boolean) = TODO()
        override suspend fun getPageList(chapter: eu.kanade.tachiyomi.source.model.SChapter) = TODO()

        override fun setupPreferenceScreen(screen: PreferenceScreen) {
            val saved = Application().getSharedPreferences("source_$id", Context.MODE_PRIVATE)
            val merge = SwitchPreferenceCompat(screen.context).apply { key = "merge" }.also(screen::addPreference)
            val official = SwitchPreferenceCompat(screen.context).apply {
                key = "official"
                setEnabled(saved.getBoolean("merge", false))
            }.also(screen::addPreference)
            merge.setOnPreferenceChangeListener { _, on -> official.setEnabled(on as Boolean); true }
        }
    }

    private fun enabled(reply: kotlinx.serialization.json.JsonElement, key: String) =
        reply.jsonObject["enabled"]!!.jsonObject[key]!!.jsonPrimitive.boolean

    @Test
    fun savingAnOptionReportsWhichOthersItEnabledOrDisabled() {
        val dir = Files.createTempDirectory("settings-test").toFile()
        try {
            Context.setDataDir(dir)
            val source = Dependent()
            assertTrue(enabled(setSetting(source, "merge", JsonPrimitive(true)), "official"))
            assertFalse(enabled(setSetting(source, "merge", JsonPrimitive(false)), "official"))
        } finally {
            dir.deleteRecursively()
        }
    }
}
