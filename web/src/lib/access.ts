// Access per area (docs/SECURITY-MODEL.md "Access per area"; backend/src/access.rs). The server enforces it;
// the app uses the same areas to hide what a member cannot reach and the edit actions of view-only areas.
export type Area = 'sales' | 'purchases' | 'inventory' | 'pos' | 'crm' | 'projects' | 'files' | 'bank' | 'accounting' | 'tax' | 'aml' | 'people' | 'payroll' | 'attendance' | 'reports' | 'settings' | 'team';
// `totals` exists for payroll only: an accountant's or a viewer's grant of payroll totals in their books.
export type Level = 'none' | 'totals' | 'view' | 'full';

export const AREAS: Area[] = ['sales', 'purchases', 'inventory', 'pos', 'crm', 'projects', 'files', 'bank', 'accounting', 'tax', 'aml', 'people', 'payroll', 'attendance', 'reports', 'settings', 'team'];
export const LEVELS: Level[] = ['none', 'view', 'full'];

// The first path segment after /c/{cid}/ → its area. Settings is not here: its page keeps a member's own
// security and preferences whatever their access, and hides the company's settings itself; nor is time, whose
// page keeps every member's own clock and shows the attendance area's tabs only to those who reach it.
const PAGES: Record<string, Area> = {
	'': 'reports',
	invoices: 'sales',
	quotes: 'sales',
	orders: 'sales',
	deliveries: 'sales',
	recurring: 'sales',
	customers: 'sales',
	items: 'sales',
	marketplaces: 'sales',
	pos: 'pos',
	crm: 'crm',
	projects: 'projects',
	files: 'files',
	expenses: 'purchases',
	documents: 'purchases',
	purchases: 'purchases',
	'purchase-orders': 'purchases',
	suppliers: 'purchases',
	'supplier-payments': 'purchases',
	claims: 'purchases',
	approvals: 'purchases',
	inventory: 'inventory',
	bank: 'bank',
	justify: 'bank',
	tax: 'tax',
	aml: 'aml',
	accounting: 'accounting',
	people: 'people',
	recruitment: 'people',
	payroll: 'payroll',
	reports: 'reports',
	team: 'team'
};

/** The area of an app page (`/c/{cid}/invoices/…`); null for pages every member reaches (settings, trash, groups). */
export function areaOf(path: string): Area | null {
	const [, c, , seg = '', sub] = path.split('/');
	if (c !== 'c') return null;
	if (seg === 'reports' && (sub === 'vat' || sub === 'cash')) return 'tax';
	// Retention held on progress invoices (`access::route_scope` "reports/retention").
	if (seg === 'reports' && sub === 'retention') return 'sales';
	// Subscriptions' recurring revenue (`access::route_scope` "reports/mrr").
	if (seg === 'reports' && sub === 'subscriptions') return 'sales';
	// The cash-flow forecast is a ledger report (`ledger/reports/cash-forecast`).
	if (seg === 'reports' && sub === 'forecast') return 'accounting';
	return Object.hasOwn(PAGES, seg) ? PAGES[seg]! : null;
}

// Pages that also show other areas' records need a view of those (`access::route_scope`). A project's page
// (`projects/`) shows its invoices and expenses; the projects list keeps time tracking, which needs projects only.
const ALSO: Record<string, Area[]> = {
	'': ['sales', 'purchases'],
	'projects/': ['sales', 'purchases'],
	// Delivery notes move stock: they show its locations (`delivery-notes` in access.rs needs a view of inventory).
	deliveries: ['inventory'],
	'deliveries/': ['inventory'],
	// Payment batches pay bills from a bank account (`access::route_scope` "payment-batches").
	'supplier-payments': ['bank'],
	'supplier-payments/': ['bank']
};

/** Every area a page needs: its own, and those whose records it shows; none for pages every member reaches. */
export function areasOf(path: string): Area[] {
	const own = areaOf(path);
	const [, , , seg = '', sub] = path.split('/');
	// The cash payments report lists purchases (`access::route_scope` "reports/cash-purchases").
	const also: Area[] = seg === 'reports' && sub === 'cash' ? ['purchases'] : (ALSO[sub ? `${seg}/` : seg] ?? []);
	return own ? [own, ...also] : [];
}

/** Whether a member sees every area, as whole-company copies need (`access::route_scope`): payroll, people and
 * attendance closed by an accountant's or a viewer's role are not restrictions (`access::split`), so only an admin's count. */
export const seesAll = (level: (a: Area) => Level, admin: boolean) =>
	AREAS.every((a) => level(a) !== 'none' || ((a === 'payroll' || a === 'people' || a === 'attendance') && !admin));

/** The levels an owner or admin can choose for an area: the role's own, then everything below it; payroll
 * closed by the role (accountant, viewer) can be raised to its totals in the books. */
export const choices = (area: Area, roleLevel: Level): Level[] =>
	area === 'payroll' && roleLevel === 'none' ? ['totals', 'none'] : LEVELS.slice(0, LEVELS.indexOf(roleLevel) + 1).reverse();
