// The theme follows the device unless this browser chose light or dark (localStorage "theme_choice"); the rule
// is in theme.ts, and app.html applies it before the first paint.
import { followDevice, resolveTheme, themeChoice, type Theme, type ThemeChoice } from './theme.ts';

const stored = (key: string) => (typeof localStorage !== 'undefined' ? localStorage.getItem(key) : null);
export const ui = $state<{ choice: ThemeChoice; theme: Theme }>({ choice: themeChoice(stored('theme_choice'), stored('theme')), theme: 'dark' });

const BG: Record<Theme, string> = { light: '#f3f2f0', dark: '#050302' };
const dark = () => matchMedia('(prefers-color-scheme: dark)');

function paint(theme: Theme) {
	ui.theme = theme;
	const root = document.documentElement;
	root.dataset.theme = theme;
	root.style.background = BG[theme];
	document.querySelector('meta[name="theme-color"]')?.setAttribute('content', BG[theme]);
}

/** Once at start: follow the device, and print in light whatever the screen shows (paper is white, as the PDFs). */
export function startTheme() {
	followDevice(dark(), () => ui.choice, paint);
	addEventListener('beforeprint', () => paint('light'));
	addEventListener('afterprint', () => paint(resolveTheme(ui.choice, dark().matches)));
}

export function setTheme(choice: ThemeChoice) {
	ui.choice = choice;
	localStorage.setItem('theme_choice', choice);
	localStorage.removeItem('theme');
	paint(resolveTheme(choice, dark().matches));
}
