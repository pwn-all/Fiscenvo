// Theme rule (plain TypeScript for the self-checks; app.html repeats it before the first paint): this browser's
// choice, else the device's light or dark setting, followed live.
export type Theme = 'light' | 'dark';
export type ThemeChoice = 'auto' | Theme;
export const THEME_CHOICES = ['auto', 'light', 'dark'] as const;

/** The stored choice; before it existed, "theme" was written on every visit, so only its "light" was a choice. */
export const themeChoice = (stored: string | null, legacy: string | null): ThemeChoice =>
	stored === 'auto' || stored === 'light' || stored === 'dark' ? stored : legacy === 'light' ? 'light' : 'auto';

export const resolveTheme = (choice: ThemeChoice, deviceDark: boolean): Theme => (choice === 'auto' ? (deviceDark ? 'dark' : 'light') : choice);

type Media = Pick<MediaQueryList, 'matches' | 'addEventListener' | 'removeEventListener'>;

/** Paints the theme now and again whenever the device switches (`media`: prefers-color-scheme: dark). */
export function followDevice(media: Media, choice: () => ThemeChoice, paint: (theme: Theme) => void): () => void {
	const run = () => paint(resolveTheme(choice(), media.matches));
	run();
	media.addEventListener('change', run);
	return () => media.removeEventListener('change', run);
}
