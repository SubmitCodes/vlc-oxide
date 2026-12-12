import { useEffect, useState } from "react"
import { getCachedProxiedImage, getProxiedImage } from "../media.actions"

/**
 * The image Discord was actually handed, not the one this screen would have picked:
 * right after a correction is saved the two differ, which is the case the card exists
 * to reveal.
 *
 * `large_image` is either an address or one of the Discord application's own asset keys.
 * An asset key is not something the renderer can fetch, and the page's CSP blocks remote
 * images anyway, so an address goes through the proxy and anything else falls back to the
 * card's placeholder.
 */
export function usePresenceArtwork(largeImage: string | undefined): string | null {
	const isRemote = Boolean(largeImage && /^https?:\/\//i.test(largeImage))
	const targetUrl = isRemote ? (largeImage ?? null) : null
	const cached = getCachedProxiedImage(targetUrl)
	const [resolved, setResolved] = useState<{ forUrl: string; dataUrl: string | null } | null>(null)

	useEffect(() => {
		if (!targetUrl || cached) {
			return
		}

		let current = true
		void getProxiedImage(targetUrl).then((url) => {
			if (current) {
				setResolved({ forUrl: targetUrl, dataUrl: url })
			}
		})
		return () => {
			current = false
		}
	}, [targetUrl, cached])

	if (!targetUrl) return null
	if (cached) return cached
	return resolved?.forUrl === targetUrl ? resolved.dataUrl : null
}
