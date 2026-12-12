import { useCallback, useLayoutEffect, useMemo, useRef } from "react"

export interface Flip {
	track: (id: string) => (node: HTMLElement | null) => void
}

/**
 * Measure, then animate the difference. A piece that lands in a slot pushes the pieces
 * beside it and the lines under it, and moving them with a transform is what keeps that
 * push off the layout: animating height or margin would relayout the card on every frame.
 *
 * Ref callbacks are cached per id so React does not detach and re-attach every node on
 * re-render (which would wipe `before` measurements), and DOM reads/writes are batched
 * into separate passes to avoid forced synchronous reflows.
 */
export function useFlip(layoutKey?: string): Flip {
	const nodes = useRef(new Map<string, HTMLElement>())
	const before = useRef(new Map<string, DOMRect>())
	const callbacks = useRef(new Map<string, (node: HTMLElement | null) => void>())
	const lastLayoutKey = useRef<string | undefined>(undefined)

	useLayoutEffect(() => {
		if (layoutKey !== undefined && layoutKey === lastLayoutKey.current && before.current.size > 0) {
			return
		}
		lastLayoutKey.current = layoutKey
		const entries = [...nodes.current.entries()]

		// Pass 1 (write): clear any active transition/transform together.
		for (const [, node] of entries) {
			node.style.transition = "none"
			node.style.transform = ""
		}

		// Pass 2 (read): measure all rects in a single layout calculation.
		const measured = new Map<string, DOMRect>()
		const deltas: Array<{ node: HTMLElement; dx: number; dy: number }> = []
		for (const [id, node] of entries) {
			const after = node.getBoundingClientRect()
			measured.set(id, after)

			const was = before.current.get(id)
			if (was === undefined) continue

			const dx = was.left - after.left
			const dy = was.top - after.top
			if (Math.abs(dx) < 0.5 && Math.abs(dy) < 0.5) continue
			deltas.push({ node, dx, dy })
		}

		// Pass 3 (write): invert moved nodes to their prior positions.
		for (const { node, dx, dy } of deltas) {
			node.style.transform = `translate3d(${dx}px, ${dy}px, 0)`
		}

		before.current = measured
		if (deltas.length === 0) return

		const frame = requestAnimationFrame(() => {
			for (const { node } of deltas) {
				node.style.transition = "transform var(--spring-enter-duration) var(--spring-enter)"
				node.style.transform = ""
			}
		})

		return () => cancelAnimationFrame(frame)
	}, [layoutKey])

	const track = useCallback((id: string) => {
		let cb = callbacks.current.get(id)
		if (!cb) {
			cb = (node: HTMLElement | null) => {
				if (node === null) {
					nodes.current.delete(id)
					before.current.delete(id)
					callbacks.current.delete(id)
					return
				}
				nodes.current.set(id, node)
			}
			callbacks.current.set(id, cb)
		}
		return cb
	}, [])

	return useMemo(() => ({ track }), [track])
}
