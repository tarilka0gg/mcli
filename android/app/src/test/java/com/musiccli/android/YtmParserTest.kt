package com.musiccli.android

import com.musiccli.android.ytm.YtmParser
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class YtmParserTest {
    @Test
    fun parsesSearchShelfWithTrackCreditsDurationAndArtwork() {
        val root = JSONObject(
            """
            {"contents":{"tabbedSearchResultsRenderer":{"tabs":[{"tabRenderer":{"content":
              {"sectionListRenderer":{"contents":[{"musicShelfRenderer":{"contents":[
                {"musicResponsiveListItemRenderer":{
                  "playlistItemData":{"videoId":"SampleID001"},
                  "flexColumns":[
                    {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[{"text":"Night Drive"}]}}},
                    {"musicResponsiveListItemFlexColumnRenderer":{"text":{"runs":[
                      {"text":"Song"}, {"text":" • "},
                      {"text":"Artist A","navigationEndpoint":{"browseEndpoint":{"browseId":"UCartist"}}},
                      {"text":" • "},
                      {"text":"Album B","navigationEndpoint":{"browseEndpoint":{"browseId":"MPREalbum"}}}
                    ]}}}
                  ],
                  "fixedColumns":[{"musicResponsiveListItemFixedColumnRenderer":{"text":{"simpleText":"3:27"}}}],
                  "thumbnail":{"musicThumbnailRenderer":{"thumbnail":{"thumbnails":[
                    {"width":120,"url":"//i.ytimg.com/large.jpg"},
                    {"width":40,"url":"https://i.ytimg.com/small.jpg"}
                  ]}}}
                }}
              ]}}]}}
            }}]}}}
            """.trimIndent(),
        )
        val track = YtmParser.searchResults(root).single()

        assertEquals("SampleID001", track.videoId)
        assertEquals("Night Drive", track.title)
        assertEquals("Artist A", track.artist)
        assertEquals("Album B", track.album)
        assertEquals(207_000L, track.durationMs)
        assertEquals("https://i.ytimg.com/large.jpg", track.thumbnailUrl)
    }

    @Test
    fun parsesTopResultAndIgnoresCollectionsAndDuplicateVideoIds() {
        val root = JSONObject(
            """
            {"contents":[
              {"musicCardShelfRenderer":{
                "title":{"simpleText":"First song"},
                "subtitle":{"simpleText":"Song • Artist A • 1:02:03"},
                "buttons":[{"buttonRenderer":{"command":{"watchEndpoint":{"videoId":"SampleID001"}}}}],
                "contents":[{"musicResponsiveListItemRenderer":{
                  "playlistItemData":{"videoId":"SampleID001"},
                  "flexColumns":[{"musicResponsiveListItemFlexColumnRenderer":{"text":{"simpleText":"First song"}}}],
                  "thumbnail":{"thumbnails":[{"width":400,"url":"https://i.ytimg.com/cover.jpg"}]}
                }}]
              }},
              {"musicCardShelfRenderer":{
                "title":{"simpleText":"A collection"},
                "subtitle":{"simpleText":"Album • Artist A"},
                "buttons":[{"buttonRenderer":{"command":{"watchEndpoint":{"videoId":"SampleID002"}}}}]
              }}
            ]}
            """.trimIndent(),
        )
        val track = YtmParser.searchResults(root).single()
        assertEquals("SampleID001", track.videoId)
        assertEquals("Artist A", track.artist)
        assertEquals(3_723_000L, track.durationMs)
        assertEquals("https://i.ytimg.com/cover.jpg", track.thumbnailUrl)
    }

    @Test
    fun handlesEmptyAndMalformedResults() {
        val root = JSONObject(
            """
            {"contents":[
              null,
              {"musicResponsiveListItemRenderer":42},
              {"musicResponsiveListItemRenderer":{"playlistItemData":{"videoId":"invalid"}}}
            ]}
            """.trimIndent(),
        )
        assertTrue(YtmParser.searchResults(root).isEmpty())
        assertFalse(YtmParser.isVideoId("bad/id12345"))
        assertTrue(YtmParser.isVideoId("Abc_123-xyz"))
    }

    @Test
    fun selectsHighestBitrateSupportedDirectHttpsAudio() {
        val root = JSONObject(
            """
            {"playabilityStatus":{"status":"OK"},"streamingData":{"adaptiveFormats":[
              {"mimeType":"audio/mp4; codecs=\"mp4a.40.2\"","bitrate":128000,"url":"https://cdn.example/low"},
              {"mimeType":"video/webm","bitrate":600000,"url":"https://cdn.example/video"},
              {"mimeType":"audio/webm; codecs=\"opus\"","bitrate":160000,"url":"https://cdn.example/best"},
              {"mimeType":"audio/webm","bitrate":180000,"signatureCipher":"url=..."},
              {"mimeType":"audio/mp4","bitrate":200000,"url":"http://cdn.example/cleartext"},
              {"mimeType":"audio/mp4","bitrate":250000,"url":"https:///no-host"}
            ]}}
            """.trimIndent(),
        )

        val audio = requireNotNull(YtmParser.audio(root))
        assertEquals("https://cdn.example/best", audio.url)
        assertEquals("audio/webm", audio.mimeType)
        assertEquals(160_000L, audio.bitrate)
    }

    @Test
    fun reportsAccountOrRegionalRestrictionsAndMissingStreams() {
        val signIn = JSONObject(
            """
            {"playabilityStatus":{"status":"LOGIN_REQUIRED"},
             "streamingData":{"adaptiveFormats":[{"mimeType":"audio/mp4","url":"https://cdn.example/audio"}]}}
            """.trimIndent(),
        )
        val regional = JSONObject(
            """{"playabilityStatus":{"status":"UNPLAYABLE","reason":"Not available in your country"}}""",
        )
        assertNull(YtmParser.audio(signIn))
        assertTrue(YtmParser.playabilityError(signIn).contains("signing in"))
        assertTrue(YtmParser.playabilityError(regional).contains("region"))
        assertTrue(YtmParser.playabilityError(JSONObject()).contains("audio stream"))
    }
}
