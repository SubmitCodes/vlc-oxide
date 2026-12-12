import { useStore } from "@nanostores/react"
import { useEffect, useState } from "react"
import { getCachedProxiedImage, getProxiedImage } from "../media.actions"
import { mediaStore } from "../media.store"

/** The resolved cover wins over VLC's own, which is the coarser of the two. */
export function useProxiedArtwork(enabled = true): string | null {
	const media = useStore(mediaStore)
	const artworkUrl = enabled ? media.contentImageUrl || media.artwork : null
	const cached = getCachedProxiedImage(artworkUrl)
	const [resolved, setResolved] = useState<{ forUrl: string; dataUrl: string | null } | null>(null)

	useEffect(() => {
		if (!artworkUrl || cached) {
			return
		}

		let cancelled = false
		void getProxiedImage(artworkUrl).then((dataUrl) => {
			if (!cancelled) {
				setResolved({ forUrl: artworkUrl, dataUrl })
			}
		})

		return () => {
			cancelled = true
		}
	}, [artworkUrl, cached])

	if (!artworkUrl) return null
	if (cached) return cached
	return resolved?.forUrl === artworkUrl ? resolved.dataUrl : null
}
