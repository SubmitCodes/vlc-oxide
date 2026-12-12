import { useStore } from "@nanostores/react"
import type { LastSentPresence } from "@shared/presence/presence.types"
import { useEffect } from "react"
import { refreshLastPresence } from "../media.actions"
import { lastPresenceStore } from "../media.store"

// The main loop ticks at 1.5s, so this reads a little behind it and never faster.
const POLL_INTERVAL = 2000

/**
 * Polled on its own rather than off the VLC status loop, which stops the moment
 * VLC is unreachable. "Cleared because VLC went away" is one of the answers this
 * reading has to keep delivering, so it cannot depend on VLC being there.
 */
export function useLastPresence(): LastSentPresence {
	useEffect(() => {
		let cancelled = false
		let timer: ReturnType<typeof setTimeout> | null = null
		let inFlight = false

		const schedule = (): void => {
			if (cancelled || document.visibilityState === "hidden") return
			if (timer !== null) clearTimeout(timer)
			timer = setTimeout(() => {
				timer = null
				void tick()
			}, POLL_INTERVAL)
		}

		const tick = async (): Promise<void> => {
			if (cancelled || document.visibilityState === "hidden" || inFlight) return
			inFlight = true
			try {
				await refreshLastPresence()
			} finally {
				inFlight = false
				schedule()
			}
		}

		const onVisibilityChange = (): void => {
			if (document.visibilityState === "hidden") {
				if (timer !== null) {
					clearTimeout(timer)
					timer = null
				}
			} else {
				void tick()
			}
		}

		void tick()
		document.addEventListener("visibilitychange", onVisibilityChange)

		return () => {
			cancelled = true
			if (timer !== null) clearTimeout(timer)
			document.removeEventListener("visibilitychange", onVisibilityChange)
		}
	}, [])

	return useStore(lastPresenceStore)
}
