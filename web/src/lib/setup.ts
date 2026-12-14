// The first-setup checklist (docs/OPERATIONS.md "First setup"): what the "Set up services" phase of the
// onboarding wizard and the dashboard reminder show. Plain TypeScript so the self-checks can import it.

/** In wizard order; backend/src/setup.rs keeps the same list. */
export const SETUP_STEPS = ['email', 'einvoicing', 'corrections', 'ai', 'payments', 'phone', 'messengers', 'bank', 'fx', 'migrate', 'crm', 'uaepass', 'team'] as const;
export type SetupStep = (typeof SETUP_STEPS)[number];
export type StepState = 'done' | 'skipped' | 'todo';
export type SetupStatus = { steps: Record<SetupStep, StepState>; dismissed: boolean };

export const isStep = (s: string | null | undefined): s is SetupStep => SETUP_STEPS.includes(s as SetupStep);

/** Steps not done yet (skipped ones included), in wizard order. */
export const unfinished = (s: SetupStatus): SetupStep[] => SETUP_STEPS.filter((id) => s.steps[id] !== 'done');

/** Steps neither done nor skipped. */
export const untouched = (s: SetupStatus): SetupStep[] => SETUP_STEPS.filter((id) => (s.steps[id] ?? 'todo') === 'todo');

/** The step to open after `from` is done or skipped: the next untouched one, wrapping around; none when all are. */
export function nextStep(s: SetupStatus, from: SetupStep): SetupStep | null {
	const at = SETUP_STEPS.indexOf(from);
	const order = [...SETUP_STEPS.slice(at + 1), ...SETUP_STEPS.slice(0, at)];
	return order.find((id) => (s.steps[id] ?? 'todo') === 'todo') ?? null;
}

/** The dashboard shows "Finish setting up" while something is left and the reminder was not dismissed. */
export const showReminder = (s: SetupStatus | null): boolean => !!s && !s.dismissed && unfinished(s).length > 0;
