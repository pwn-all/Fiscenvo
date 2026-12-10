// Dark is the brand default; light is a per-device choice remembered in localStorage.
export type Theme = 'dark' | 'light';

export const ui = $state<{ theme: Theme }>({
	theme: typeof localStorage !== 'undefined' && localStorage.getItem('theme') === 'light' ? 'light' : 'dark'
});

export function applyTheme(theme: Theme = ui.theme) {
	ui.theme = theme;
	localStorage.setItem('theme', theme);
	const root = document.documentElement;
	root.dataset.theme = theme;
	root.style.background = theme === 'light' ? '#f3f2f0' : '#050302';
	document.querySelector('meta[name="theme-color"]')?.setAttribute('content', theme === 'light' ? '#f3f2f0' : '#050302');
}
