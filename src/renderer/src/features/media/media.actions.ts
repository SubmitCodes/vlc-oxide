import { vlcStatusStore } from "@renderer/features/vlc/vlc.store"
import { logger } from "@renderer/lib/utils"
import type { LastSentPresence } from "@shared/presence/presence.types"
import type { VlcStatus } from "@shared/vlc/vlc.types"
import { type InfoStamp, mergeVlcStatus, stampsAgree } from "./media.mapper"
import { type MediaState, correctionStore, lastPresenceStore, mediaStore } from "./media.store"

const PROXIED_IMAGE_CACHE_MAX = 16
const proxiedImageCache = new Map<string, string>()
const proxiedImageInflight = new Map<string, Promise<string | null>>()

/**
 * Bumped by every correction the user writes. A read that was asked for under
 * an older count describes a file the app has since been told it got wrong.
 */
let corrections = 0
let enrichedForFile: string | null = null
let enrichedAtCorrections = -1

function stampNow(): InfoStamp {
	return { file: mediaStore.get().fileTitle, corrections }
}

function sameVisibleMedia(a: MediaState, b: MediaState): boolean {
	return (
		a.mediaStatus === b.mediaStatus &&
		a.title === b.title &&
		a.artist === b.artist &&
		a.album === b.album &&
		a.duration === b.duration &&
		a.artwork === b.artwork &&
		a.fileTitle === b.fileTitle &&
		a.mediaType === b.mediaType &&
		a.contentType === b.contentType &&
		a.contentImageUrl === b.contentImageUrl &&
		a.contentImageSourceUrl === b.contentImageSourceUrl &&
		a.season === b.season &&
		a.episode === b.episode &&
		a.year === b.year &&
		a.overrideKey === b.overrideKey &&
		a.overrideActive === b.overrideActive &&
		a.overrideBinding === b.overrideBinding &&
		a.nameSource === b.nameSource
	)
}

function sameLastPresence(a: LastSentPresence, b: LastSentPresence): boolean {
	if (a.kind !== b.kind) return false
	if (a.kind === "unknown") return true
	if (a.kind === "cleared" && b.kind === "cleared") {
		return a.reason === b.reason
	}
	if (a.kind === "sent" && b.kind === "sent") {
		return (
			a.sentAt === b.sentAt &&
			a.applicationName === b.applicationName &&
			a.presence.details === b.presence.details &&
			a.presence.state === b.presence.state &&
			a.presence.name === b.presence.name &&
			a.presence.large_image === b.presence.large_image &&
			a.presence.large_text === b.presence.large_text &&
			a.presence.small_image === b.presence.small_image &&
			a.presence.small_text === b.presence.small_text &&
			a.presence.start_timestamp === b.presence.start_timestamp &&
			a.presence.end_timestamp === b.presence.end_timestamp &&
			a.presence.activity_type === b.presence.activity_type
		)
	}
	return false
}

/** Returns true when the active file changed or was cleared. */
export function updateFromVlcStatus(status: VlcStatus | null): boolean {
	const previous = mediaStore.get()
	const next = mergeVlcStatus(previous, status)
	const fileChanged = previous.fileTitle !== next.fileTitle || previous.mediaType !== next.mediaType
	if (fileChanged || !next.fileTitle) {
		enrichedForFile = null
	}
	if (!sameVisibleMedia(previous, next)) {
		mediaStore.set(next)
	}
	return fileChanged
}

export function needsMediaInfoRefresh(): boolean {
	const current = mediaStore.get()
	if (!current.fileTitle || current.mediaStatus === "stopped") return false
	return enrichedForFile !== current.fileTitle || enrichedAtCorrections !== corrections
}

export async function refreshMediaInfo(): Promise<void> {
	try {
		if (vlcStatusStore.get() !== "connected") {
			return
		}

		const asked = stampNow()
		const mediaInfo = await window.api.media.getMediaInfo()

		if (!stampsAgree(asked, stampNow())) {
			return
		}

		const previous = mediaStore.get()
		if (!mediaInfo || !mediaInfo.active) {
			enrichedForFile = null
			const cleared: MediaState = {
				...previous,
				contentType: null,
				contentImageUrl: null,
				contentImageSourceUrl: null,
				season: null,
				episode: null,
				year: null,
				overrideKey: null,
				overrideActive: false,
				overrideBinding: null,
				nameSource: null,
			}
			if (!sameVisibleMedia(previous, cleared)) {
				mediaStore.set(cleared)
			}
			return
		}

		// Every field below falls back to what this same answer says the file is
		// called, never to what the screen already held. A removed correction
		// reports nothing in its place, and falling back to the screen would leave
		// the words the user just deleted sitting there until the file changed.
		const fileTitle = mediaInfo.media?.title || previous.fileTitle

		const next: MediaState = {
			...previous,
			contentType: mediaInfo.content_type || null,
			contentImageUrl: mediaInfo.content_image_url || null,
			contentImageSourceUrl: mediaInfo.content_image_source_url || null,
			title:
				mediaInfo.content_metadata?.clean_title ||
				mediaInfo.content_metadata?.title ||
				mediaInfo.content_metadata?.movie_name ||
				mediaInfo.content_metadata?.show_name ||
				mediaInfo.content_metadata?.anime_name ||
				fileTitle,
			// A correction on a file with no tags arrives here, the same way a catalog
			// title does above, so the screen shows what Discord is about to show.
			artist: mediaInfo.content_metadata?.artist || mediaInfo.media?.artist || null,
			fileTitle,
			mediaType: mediaInfo.mediaType || previous.mediaType,
			season: mediaInfo.content_metadata?.season || null,
			episode: mediaInfo.content_metadata?.episode || null,
			year: mediaInfo.content_metadata?.year || null,
			// Written together or not at all by the handler, so an absent key means
			// the store would refuse this file rather than that nothing is playing.
			overrideKey: mediaInfo.override_key || null,
			overrideActive: mediaInfo.override_active === true,
			overrideBinding: mediaInfo.override_binding ?? null,
			nameSource: mediaInfo.content_name_source ?? null,
		}

		enrichedForFile = fileTitle
		enrichedAtCorrections = asked.corrections

		if (!sameVisibleMedia(previous, next)) {
			mediaStore.set(next)
		}
	} catch (error) {
		logger.error(`Error fetching media info: ${error}`)
	}
}

/**
 * Carry a correction the store has already accepted through to the screen.
 *
 * The write is done by the time this is called, so the panel says so at once
 * rather than at whatever point the two second poll next comes round. What
 * takes time is the answer the correction buys: the caches it shadows were
 * evicted, and for a file that carried no tags the corrected words go back out
 * to the catalogs to find the cover. That wait is the reason this reports
 * itself instead of running quietly.
 */
export async function applyCorrection(key: string, outcome: "saved" | "removed"): Promise<void> {
	corrections += 1
	enrichedForFile = null

	const applying = { kind: "applying", key, outcome } as const
	correctionStore.set(applying)

	const current = mediaStore.get()
	if (current.overrideKey === key) {
		mediaStore.set({ ...current, overrideActive: outcome === "saved" })
	}

	try {
		await refreshMediaInfo()
	} finally {
		// Only the correction still being waited on settles: a second one saved
		// over the top of this one owns the row from that moment.
		if (correctionStore.get() === applying) {
			correctionStore.set({ kind: "settled" })
		}
	}
}

/**
 * The user's verdict on a name the app matched from the audio: refuse it, and
 * the file speaks for itself again, or take that refusal back.
 *
 * Both go through the correction store, because a refusal is a correction. It
 * is listed in Settings beside the ones the user typed and it is removed the
 * same way, which is the only reason it can be trusted to be temporary.
 */
export async function decideAudioMatch(
	key: string,
	sourceFilename: string,
	action: "refuse" | "restore",
): Promise<void> {
	try {
		if (action === "restore") {
			await window.api.overrides.remove(key)
		} else {
			const result = await window.api.overrides.save(key, { kind: "as-is", sourceFilename })
			if (!result.saved) {
				logger.error(`The store refused to file the decision: ${result.reason}`)
				return
			}
		}
	} catch (error) {
		logger.error(`Failed to file a decision about the audio match: ${error}`)
		return
	}

	await applyCorrection(key, action === "restore" ? "removed" : "saved")
}

/** Reported rather than rebuilt: Home reveals a mismatch, so it must not be able to invent one. */
export async function refreshLastPresence(): Promise<void> {
	try {
		const next = await window.api.discord.getLastPresence()
		if (!sameLastPresence(lastPresenceStore.get(), next)) {
			lastPresenceStore.set(next)
		}
	} catch (error) {
		logger.error(`Error fetching the last presence: ${error}`)
	}
}

export function getCachedProxiedImage(url: string | null | undefined): string | null {
	if (!url) return null
	if (url.startsWith("data:")) return url
	return proxiedImageCache.get(url) ?? null
}

/** Through the main process, because the page's CSP blocks a remote image outright. */
export async function getProxiedImage(url: string | null): Promise<string | null> {
	if (!url) return null
	if (url.startsWith("data:")) return url

	const cached = proxiedImageCache.get(url)
	if (cached) {
		proxiedImageCache.delete(url)
		proxiedImageCache.set(url, cached)
		return cached
	}

	const pending = proxiedImageInflight.get(url)
	if (pending) {
		return pending
	}

	const request = window.api.image
		.getAsDataUrl(url)
		.then((dataUrl) => {
			if (dataUrl) {
				proxiedImageCache.delete(url)
				while (proxiedImageCache.size >= PROXIED_IMAGE_CACHE_MAX) {
					const oldest = proxiedImageCache.keys().next().value
					if (oldest === undefined) break
					proxiedImageCache.delete(oldest)
				}
				proxiedImageCache.set(url, dataUrl)
			}
			return dataUrl
		})
		.catch((error) => {
			logger.error(`Error proxying image: ${error}`)
			return null
		})
		.finally(() => {
			if (proxiedImageInflight.get(url) === request) {
				proxiedImageInflight.delete(url)
			}
		})

	proxiedImageInflight.set(url, request)
	return request
}
