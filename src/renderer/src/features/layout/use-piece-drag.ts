import type { LayoutPiece } from "@shared/presence/layout"
import type { PointerEvent as ReactPointerEvent, RefObject } from "react"
import { useEffect, useRef, useState } from "react"

/** Where a dragged piece came from. Null means the palette, so the drop makes a new one. */
export interface DragOrigin {
	lineIndex: number
	pieceId: string
}

export interface DragTarget {
	lineIndex: number
	/** Where it would land among the pieces already on that line. */
	index: number
}

export interface DragState {
	piece: LayoutPiece
	label: string
	origin: DragOrigin | null
	/** Held so the piece sits under the finger exactly where it was grabbed. */
	offsetX: number
	offsetY: number
	x: number
	y: number
	/** Where it would go back to when it is dropped on nothing. */
	homeX: number
	homeY: number
	over: DragTarget | null
	/** A drag only counts once the pointer has really moved, so a click stays a click. */
	moved: boolean
	returning: boolean
}

const THRESHOLD = 4

export interface PieceDrag {
	state: DragState | null
	ghostRef: RefObject<HTMLDivElement>
	begin: (
		event: ReactPointerEvent<HTMLElement>,
		piece: LayoutPiece,
		label: string,
		origin: DragOrigin | null,
	) => void
	/** True while the pointer that just went up was a real drag, so the click is not a click. */
	consumedClick: () => boolean
}

function sameTarget(a: DragTarget | null, b: DragTarget | null): boolean {
	if (a === b) return true
	if (a === null || b === null) return false
	return a.lineIndex === b.lineIndex && a.index === b.index
}

/**
 * Pointer events rather than the native drag and drop API: its ghost image and its cursor
 * cannot be styled, and in a frameless Electron window it behaves worse than it looks.
 */
export function usePieceDrag(onDrop: (state: DragState, target: DragTarget) => void): PieceDrag {
	const [state, setState] = useState<DragState | null>(null)
	const pointer = useRef<number | null>(null)
	const dragged = useRef(false)
	const settling = useRef<number | null>(null)
	const held = useRef<DragState | null>(null)
	const onDropRef = useRef(onDrop)
	const ghostRef = useRef<HTMLDivElement>(null)
	const liveCoords = useRef({ x: 0, y: 0 })
	const rafId = useRef<number | null>(null)

	held.current = state
	onDropRef.current = onDrop

	useEffect(
		() => () => {
			if (settling.current !== null) window.clearTimeout(settling.current)
			if (rafId.current !== null) cancelAnimationFrame(rafId.current)
		},
		[],
	)

	const isTracking = state !== null && !state.returning

	useEffect(() => {
		if (!isTracking) return

		function applyMove(): void {
			rafId.current = null
			const current = held.current
			if (current === null || current.returning) return

			const { x, y } = liveCoords.current
			const travelled =
				Math.abs(x - current.homeX - current.offsetX) +
				Math.abs(y - current.homeY - current.offsetY)
			const moved = current.moved || travelled > THRESHOLD

			if (moved && ghostRef.current) {
				ghostRef.current.style.transform = `translate3d(${x + current.offsetX}px, ${y + current.offsetY}px, 0)`
			}

			const over = moved ? targetAt(x, y) : null
			if (moved !== current.moved || !sameTarget(over, current.over)) {
				const next: DragState = { ...current, x, y, moved, over }
				held.current = next
				setState(next)
			}
		}

		function move(event: PointerEvent): void {
			if (event.pointerId !== pointer.current) return
			liveCoords.current = { x: event.clientX, y: event.clientY }
			if (rafId.current === null) {
				rafId.current = requestAnimationFrame(applyMove)
			}
		}

		function end(event: PointerEvent): void {
			if (event.pointerId !== pointer.current) return
			pointer.current = null
			if (rafId.current !== null) {
				cancelAnimationFrame(rafId.current)
				rafId.current = null
			}

			// The drop is read outside the updater on purpose: React may run an updater more
			// than once, and a piece would land twice from one gesture.
			const current = held.current
			if (current === null) return
			dragged.current = current.moved

			const finalX = event.clientX
			const finalY = event.clientY
			const target = current.moved ? targetAt(finalX, finalY) : null
			if (target !== null) {
				held.current = null
				setState(null)
				onDropRef.current({ ...current, x: finalX, y: finalY }, target)
				return
			}
			if (!current.moved) {
				held.current = null
				setState(null)
				return
			}

			// Dropped on nothing, so it goes back where it was grabbed from rather than
			// disappearing, which would read as the app having eaten it.
			if (settling.current !== null) window.clearTimeout(settling.current)
			settling.current = window.setTimeout(() => {
				settling.current = null
				held.current = null
				setState(null)
			}, 240)
			const returningState: DragState = {
				...current,
				x: finalX,
				y: finalY,
				returning: true,
				over: null,
			}
			held.current = returningState
			setState(returningState)
		}

		window.addEventListener("pointermove", move)
		window.addEventListener("pointerup", end)
		window.addEventListener("pointercancel", end)

		return () => {
			if (rafId.current !== null) {
				cancelAnimationFrame(rafId.current)
				rafId.current = null
			}
			window.removeEventListener("pointermove", move)
			window.removeEventListener("pointerup", end)
			window.removeEventListener("pointercancel", end)
		}
	}, [isTracking])

	return {
		state,
		ghostRef,
		begin(event, piece, label, origin) {
			if (event.button !== 0) return
			if (settling.current !== null) {
				window.clearTimeout(settling.current)
				settling.current = null
			}
			const rect = event.currentTarget.getBoundingClientRect()
			pointer.current = event.pointerId
			dragged.current = false
			liveCoords.current = { x: event.clientX, y: event.clientY }

			// Capture keeps the stream on the piece when the pointer leaves the window. The
			// listeners below already cover the drag without it, so a refusal is not a failure.
			try {
				event.currentTarget.setPointerCapture(event.pointerId)
			} catch {
				// The pointer went away between the event and this call.
			}

			const initial: DragState = {
				piece,
				label,
				origin,
				offsetX: rect.left - event.clientX,
				offsetY: rect.top - event.clientY,
				x: event.clientX,
				y: event.clientY,
				homeX: rect.left,
				homeY: rect.top,
				over: null,
				moved: false,
				returning: false,
			}
			held.current = initial
			setState(initial)
		},
		consumedClick() {
			const was = dragged.current
			dragged.current = false
			return was
		},
	}
}

/**
 * Asking the document what is under the pointer beats caching rectangles: the card opens a
 * gap as the piece moves over it, and a cached rectangle would drop it where the slot was.
 */
function targetAt(x: number, y: number): DragTarget | null {
	const element = document.elementFromPoint(x, y)
	if (element === null) return null

	const slot = element.closest("[data-slot-index]")
	if (!(slot instanceof HTMLElement)) return null

	const lineIndex = Number(slot.dataset.slotIndex)
	if (!Number.isInteger(lineIndex)) return null

	const placed = [...slot.querySelectorAll("[data-piece-index]")].filter(
		(node): node is HTMLElement => node instanceof HTMLElement,
	)

	for (const node of placed) {
		const rect = node.getBoundingClientRect()
		if (x < rect.left + rect.width / 2) {
			return { lineIndex, index: Number(node.dataset.pieceIndex) }
		}
	}

	return { lineIndex, index: placed.length }
}
