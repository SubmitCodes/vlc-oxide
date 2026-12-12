import { useStore } from "@nanostores/react"
import logo from "@renderer/assets/logo.png"
import { useDiscordHealth } from "@renderer/features/discord/hooks/use-discord-health"
import { HomePage } from "@renderer/features/home"
import { useAppInit } from "@renderer/hooks/use-app-init"
import { cn } from "@renderer/lib/utils"
import { Titlebar, mainScrolledStore } from "@renderer/shell/titlebar"
import { isFirstRun } from "@renderer/stores/config.store"
import { Suspense, lazy, useEffect, useRef, useState } from "react"
import { Route, Router, Switch, useLocation } from "wouter"
import { useHashLocation } from "wouter/use-hash-location"

const FirstRunPage = lazy(() =>
	import("@renderer/features/onboarding").then((m) => ({ default: m.FirstRunPage })),
)
const LayoutPage = lazy(() =>
	import("@renderer/features/layout").then((m) => ({ default: m.LayoutPage })),
)
const SettingsPage = lazy(() =>
	import("@renderer/features/settings").then((m) => ({ default: m.SettingsPage })),
)

/** Long enough that a fast start never flashes a loader nobody asked for. */
const LOADER_DELAY = 400

const IS_MAC = window.api.app.platform === "darwin"

function MainScrollPane(): JSX.Element {
	const [location] = useLocation()
	const mainRef = useRef<HTMLElement>(null)
	const lastLocation = useRef(location)

	useEffect(() => {
		if (lastLocation.current === location) return
		lastLocation.current = location
		if (mainRef.current) {
			mainRef.current.scrollTop = 0
		}
		mainScrolledStore.set(false)
	}, [location])

	return (
		<main
			ref={mainRef}
			onScroll={(event) => {
				const next = event.currentTarget.scrollTop > 0
				if (mainScrolledStore.get() !== next) {
					mainScrolledStore.set(next)
				}
			}}
			className="scroll-region min-h-0 px-6 pt-6 pb-8"
		>
			<div className="mx-auto w-full max-w-[880px]">
				<Suspense fallback={null}>
					<Switch>
						<Route path="/" component={HomePage} />
						<Route path="/layout" component={LayoutPage} />
						<Route path="/settings" component={SettingsPage} />
						<Route>
							<h2 className="type-hero text-strong">Not found</h2>
							<p className="type-body mt-2 text-muted-foreground">That page does not exist.</p>
						</Route>
					</Switch>
				</Suspense>
			</div>
		</main>
	)
}

function App(): JSX.Element {
	const loading = useAppInit()
	const firstRun = useStore(isFirstRun)
	const [loaderVisible, setLoaderVisible] = useState(false)

	useDiscordHealth()

	// The spinner loops, and it should not run while nobody is looking.
	useEffect(() => {
		const root = document.documentElement

		const syncIdle = (): void => {
			const idle = !document.hasFocus() || document.visibilityState !== "visible"
			root.toggleAttribute("data-window-idle", idle)
		}

		syncIdle()
		window.addEventListener("focus", syncIdle)
		window.addEventListener("blur", syncIdle)
		document.addEventListener("visibilitychange", syncIdle)

		return () => {
			window.removeEventListener("focus", syncIdle)
			window.removeEventListener("blur", syncIdle)
			document.removeEventListener("visibilitychange", syncIdle)
			root.removeAttribute("data-window-idle")
		}
	}, [])

	useEffect(() => {
		if (!loading) {
			return
		}

		const timer = window.setTimeout(() => setLoaderVisible(true), LOADER_DELAY)
		return () => window.clearTimeout(timer)
	}, [loading])

	if (loading) {
		return (
			<div className="flex h-dvh items-center justify-center bg-chrome">
				<div
					className={cn(
						"flex flex-col items-center gap-4 transition-opacity ease-out-soft",
						"[transition-duration:var(--spring-enter-duration)]",
						loaderVisible ? "opacity-100" : "opacity-0",
					)}
				>
					<img src={logo} alt="" className="size-8" />
					<p className="type-caption text-muted-foreground">Starting</p>
				</div>
			</div>
		)
	}

	if (firstRun) {
		return (
			<Suspense fallback={null}>
				<FirstRunPage />
			</Suspense>
		)
	}

	return (
		<Router hook={useHashLocation}>
			<div className="grid h-dvh grid-rows-[48px_1fr] bg-canvas text-body">
				<Titlebar isMac={IS_MAC} />
				<MainScrollPane />
			</div>
		</Router>
	)
}

export default App
