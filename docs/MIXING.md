# Mixing songs into each other: feasibility and design

Measured on 2026-12-16 with MusicKit JS 3.2646 in QtWebEngine.

## Verdict

**Overlapping crossfade is feasible.** Beat-matched, key-matched "DJ" mixing is not.

## What Apple Music offers

| Question | Answer |
|---|---|
| Does MusicKit JS crossfade? | No. It has no crossfade or overlap API. It only does gapless album transitions. |
| Can one instance play two songs? | No. It has one player. |
| Can a page have two instances? | Yes. `MusicKit.enableMultipleInstances()` is public, and each instance gets its own `<audio>` element. |
| Does Apple allow two DRM streams at once? | Yes on the account tested: two full songs played together for over 10 s with no errors. Apple can change this; MusicKit has a `DEVICE_LIMIT` error for refusals. |
| Is there tempo, key or loudness data? | No. The catalog API has no audio features, and Apple's AutoMix is not exposed to the web. |
| Can we analyse the audio ourselves? | Not the protected stream. We don't try to get at decrypted audio. |

## Design

MusicKit owns the queue (shuffle, autoplay, radio stations) inside one instance. Moving
playback between two instances would mean copying that state at every song change, so the
main deck keeps the queue and a second **tail deck** only ever plays the last seconds of
the outgoing song:

1. ~15 s before the fade, the tail deck loads the current song, almost silent, seeks to
   where the main deck is and lines itself up.
2. At the fade point the audio is handed to the tail deck.
3. The main deck skips to the next song and fades it in while the tail deck fades out.

Any failure (not lined up in time, licence refused, no next song) falls back to the old
fade-out / fade-in on one deck.

## Lining the decks up

The handover is the same audio on two elements, so it has to be close. Measured by
recording 30 s previews into a null sink and correlating with the source:

| Method | Error at the handover |
|---|---|
| Nudge `playbackRate` | 75 ms |
| Seek, tail deck at volume 0 | 62 to 88 ms. Chromium moves silent elements to a stand-in clock |
| Seek, tail deck at 0.001 | 38 to 54 ms |
| Same, aiming 45 ms ahead | +6, -11, -6, +4, +2 ms |

### Full songs (signed in)

Previews are small files that load whole. A full song streams into the element as it plays,
and setting `currentTime` past the loaded part stops at its edge, so the tail deck first
seeks with MusicKit's `seekToTime` (which fetches that part) and only then lines up.

Full songs also need **no** correction: with the 45 ms one, the tail deck was heard 41 and
57 ms ahead. Without it, measured on the speaker monitor against each song recorded on its
own, it was 3.5 and 1 ms off. So the correction applies to signed-out previews only
(`PREVIEW_BIAS` in `engine/engine.py`). All of this was measured on one machine (PipeWire,
built-in speakers).

## Limits

- Relies on MusicKit internals (`_mediaItemPlayback._currentPlayer`) for exact positions.
  If Apple renames them, mixing switches itself off and the old fade is used.
- The next song starts when the fade starts, so the UI and MPRIS change then. Apple's own
  play reporting sees the outgoing song as skipped just before its end.
- No mixing: repeat one, last song in the queue, sleep at end of song, music videos,
  songs under 30 s, and consecutive album tracks (which stay gapless).

## Possible later work

Apple's timed lyrics give the first and last sung moment of many songs. They could choose
better fade points, for example starting the next song once the singing has ended.
