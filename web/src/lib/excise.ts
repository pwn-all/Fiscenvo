// UAE Excise Tax types (backend/src/excise.rs, docs/EXCISE.md).

/** Cabinet Decision No. 197 of 2025, Art. 2 and 10; `carbonated` only for periods before 2026. */
export const EXCISE_CATEGORIES = ['cigarettes', 'tobacco', 'e_liquid', 'e_device', 'energy', 'sweetened', 'carbonated'] as const;
export type ExciseCategory = (typeof EXCISE_CATEGORIES)[number];
export const EXCISE_ACTIVITIES = ['importer', 'producer', 'stockpiler', 'warehouse_keeper'] as const;
/** What a receipt or a negative adjustment of excise goods is for excise. */
export const RECEIPT_EVENTS = ['import', 'production'] as const;
export const ADJUSTMENT_EVENTS = ['input', 'consumed', 'lost', 'destroyed'] as const;
/** Goods that carry digital tax stamps today (FTA Decision No. 3 of 2021): cigarettes and water-pipe tobacco. */
export const STAMP_CATEGORIES: ExciseCategory[] = ['cigarettes', 'tobacco'];
/** Categories with a minimum excise price per cigarette, gram or ml (Cabinet Decision No. 137 of 2026). */
export const CONTENT_CATEGORIES: ExciseCategory[] = ['cigarettes', 'tobacco', 'e_liquid'];
export const EXCISE_BOXES = ['1', '2', '3', '4', '5', '6', '7', '8'] as const;

export type ExciseItem = {
	category: ExciseCategory;
	retail_price: string;
	standard_price?: string | null;
	content?: string | null;
	volume_l?: string | null;
	sugar_g?: string | null;
	/** The FTA-accepted laboratory report in Files: a lower sugar band applies from `accepted_on` (CD 197/2025 Art. 13(4)). */
	lab_report?: { file_id: string; version_id: string; accepted_on: string; accredited: boolean } | null;
	stamps: boolean;
};

export type ExciseProfile = {
	registered: boolean;
	trn?: string | null;
	registered_from?: string | null;
	activities: string[];
	export_evidence: boolean;
};

export type StampRange = {
	id: string;
	item_id: string;
	item_name: string;
	movement_id?: string | null;
	first: string;
	last: string;
	quantity: string;
	order_ref?: string | null;
	date: string;
	cost?: string | null;
	expense_id?: string | null;
	notes?: string | null;
	recorded_by?: string | null;
};
export type StampOverride = { id: string; source_id: string; reason: string; by: string; at: string };

export type ExciseLine = {
	date: string;
	item_id: string;
	item_code: string;
	item_name: string;
	designated_price: string;
	quantity: string;
	value: string;
	tax: string;
	kind: string;
	box: string;
	zone?: string | null;
	source: 'stock' | 'transfer' | 'invoice';
	source_id: string;
	reference: string;
};
export type ZoneMovement = {
	date: string;
	zone: string;
	movement: string;
	item_code: string;
	item_name: string;
	designated_price: string;
	quantity: string;
	other_zone?: string | null;
	reference: string;
};
export type ExciseBox = { box: (typeof EXCISE_BOXES)[number]; value: string; tax: string; adjustment: string | null; value_adjustment: string | null };
/** One item of the EX203D stockpiling schedule (Executive Regulation Art. 11). */
export type Stockpile = { item_id: string; date: string; previous_duty: string; excluded: string; reason: string; audited: boolean };
export type StockpileLine = {
	item_name: string;
	kind: string;
	on_hand: string;
	acquired: string;
	sold: string;
	average_stock: string;
	quantity: string;
	value: string;
	tax: string;
};
export type ExciseFigures = {
	stockpile_categories?: { category: string; value: string; tax: string }[];
	boxes: ExciseBox[];
	payable: string;
	carried_forward: string | null;
	excise_trn?: string | null;
	declarations: { stockpile?: StockpileLine[]; imports: ExciseLine[]; production: ExciseLine[]; releases: ExciseLine[]; deductible: ExciseLine[]; zone_movements: ZoneMovement[] };
};
