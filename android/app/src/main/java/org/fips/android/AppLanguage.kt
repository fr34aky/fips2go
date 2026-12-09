package org.fips.android

import android.content.Context
import androidx.appcompat.app.AppCompatDelegate
import android.icu.util.ULocale
import androidx.core.os.LocaleListCompat
import org.xmlpull.v1.XmlPullParser
import java.util.Locale

/**
 * The app's own language (Settings → Appearance → Language), apart from the
 * phone's. AppCompat keeps the choice, so there is no preference of ours:
 * on Android 13 and later it is the system's per-app language, the one the
 * phone's own app settings show and change too; earlier, AppCompat stores it
 * itself (`autoStoreLocales` in the manifest) and applies it to every
 * activity as it starts. There only activities follow it: the notification
 * and text made in the service keep the phone's language.
 */
object AppLanguage {

    /** The language tags of `res/xml/locales_config.xml`, in its order. */
    fun available(context: Context): List<String> {
        val tags = ArrayList<String>()
        context.resources.getXml(R.xml.locales_config).use { p ->
            while (p.next() != XmlPullParser.END_DOCUMENT) {
                if (p.eventType == XmlPullParser.START_TAG && p.name == "locale") {
                    p.getAttributeValue(ANDROID_NS, "name")?.let { tags.add(it) }
                }
            }
        }
        return tags
    }

    /**
     * The entry of [tags] the app is set to, or "" when it follows the phone.
     * A choice made elsewhere that is not in the list exactly (Android 13's
     * settings may hold `fa-IR`) maps to the entry of its language and
     * script: `zh-TW` is written in another script than `zh-Hans`, gets no
     * translation, and is not shown as it.
     */
    fun chosen(tags: List<String>): String {
        val locales = AppCompatDelegate.getApplicationLocales()
        if (locales.isEmpty) return ""
        val set = locales[0] ?: return ""
        val known = tags.filter { it.isNotEmpty() }
        known.firstOrNull { Locale.forLanguageTag(it) == set }?.let { return it }
        val want = likely(set)
        return known.firstOrNull { likely(Locale.forLanguageTag(it)) == want } ?: ""
    }

    /** Language and script, the script filled in when not given (fa → fa-Arab, zh-TW → zh-Hant). */
    private fun likely(locale: Locale): Pair<String, String> =
        ULocale.addLikelySubtags(ULocale.forLocale(locale)).let { it.language to it.script }

    /** Sets the app's language; "" follows the phone. Activities are recreated in it. */
    fun choose(tag: String) {
        AppCompatDelegate.setApplicationLocales(
            if (tag.isEmpty()) LocaleListCompat.getEmptyLocaleList()
            else LocaleListCompat.forLanguageTags(tag)
        )
    }

    /** A language's name in that language: English, فارسی, Русский, 中文（简体）. */
    fun name(tag: String): String {
        val locale = Locale.forLanguageTag(tag)
        return locale.getDisplayName(locale).replaceFirstChar { it.titlecase(locale) }
    }

    private const val ANDROID_NS = "http://schemas.android.com/apk/res/android"
}
