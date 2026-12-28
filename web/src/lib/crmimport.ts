// Moving a CRM from another app (docs/CRM-IMPORT.md): reading its export files (CSV, XLSX, Bitrix24's
// HTML ".xls", Salesforce's ZIP), recognising each file and its columns by preset, and turning the rows
// into the bundle POST /crm/import takes. Pure functions; the server checks everything again.
import { countryCode } from './countries.ts';
import { INVALID_CELL, columnCells, decode, elements, excelDate, normDate, normDecimal, parseCsv, readXlsx, unzip, xmlText, type Csv, type DateFormat } from './importers.ts';

export type CrmSource = 'salesforce' | 'hubspot' | 'zoho' | 'pipedrive' | 'dynamics' | 'freshsales' | 'bitrix24' | 'kommo' | 'other';
export const CRM_SOURCES: CrmSource[] = ['salesforce', 'hubspot', 'zoho', 'pipedrive', 'dynamics', 'freshsales', 'bitrix24', 'kommo', 'other'];
/** Apps read through their API: with a token the user creates, or (Salesforce) the company's own OAuth app. */
export const API_SOURCES: Partial<Record<CrmSource, 'token' | 'oauth'>> = {
	hubspot: 'token',
	pipedrive: 'token',
	freshsales: 'token',
	bitrix24: 'token',
	kommo: 'token',
	salesforce: 'oauth'
};
export const CRM_NAME: Record<CrmSource, string> = {
	salesforce: 'Salesforce',
	hubspot: 'HubSpot',
	zoho: 'Zoho CRM',
	pipedrive: 'Pipedrive',
	dynamics: 'Dynamics 365 Sales',
	freshsales: 'Freshsales',
	bitrix24: 'Bitrix24',
	kommo: 'Kommo (amoCRM)',
	other: ''
};

export type FileKind = 'accounts' | 'contacts' | 'deals' | 'notes' | 'tasks' | 'users' | 'stages';
export const FILE_KINDS: FileKind[] = ['accounts', 'contacts', 'deals', 'notes', 'tasks', 'users', 'stages'];
const LINKS = ['account', 'account_name', 'contact', 'contact_name', 'deal', 'deal_name', 'parent', 'parent_name'];
/** The fields of each kind, as the bundle names them; `won`, `closed`, `record_type` and the name parts only help. */
export const FIELDS: Record<FileKind, string[]> = {
	accounts: ['id', 'name', 'trn', 'email', 'phone', 'website', 'street', 'city', 'region', 'postal_code', 'country'],
	contacts: ['id', 'name', 'first_name', 'last_name', 'title', 'email', 'phone', 'account', 'account_name', 'street', 'city', 'region', 'postal_code', 'country', 'record_type'],
	deals: ['id', 'title', 'account', 'account_name', 'contact', 'contact_name', 'amount', 'currency', 'stage', 'status', 'won', 'closed', 'close_date', 'owner', 'description', 'created', 'closed_date'],
	notes: ['id', 'kind', 'subject', 'body', 'date', 'owner', ...LINKS],
	tasks: ['id', 'kind', 'subject', 'body', 'date', 'done', 'owner', ...LINKS],
	users: ['id', 'email', 'name', 'first_name', 'last_name'],
	stages: ['id', 'name', 'kind', 'won', 'closed']
};

/** Header key: lower case, letters and digits of any script ("Deal - Stage" → "dealstage", "Стадия сделки" → "стадиясделки"). */
export const hkey = (s: string) => s.toLowerCase().replace(/[^\p{L}\p{N}]/gu, '');

// Headers every app is tried with, after its own. Written as the apps write them; compared with `hkey`.
const COMMON: Record<FileKind, Record<string, string[]>> = {
	accounts: {
		id: ['Record ID', 'ID', 'Account ID', 'Company ID', 'Organization ID'],
		name: ['Account Name', 'Company name', 'Company', 'Organization name', 'Organisation name', 'Name', 'Title', 'Название компании', 'Название', 'Наименование', 'Компания'],
		trn: ['TRN', 'VAT number', 'VAT registration number', 'Tax registration number', 'Tax ID', 'TRN__c', 'VAT_Number__c'],
		email: ['Email', 'E-mail', 'Email address', 'Work e-mail', 'Рабочий e-mail', 'Email (work)'],
		phone: ['Phone', 'Phone Number', 'Main Phone', 'Work phone', 'Рабочий телефон', 'Телефон'],
		website: ['Website', 'Company Domain Name', 'Website URL', 'Web', 'Domain', 'Корпоративный сайт', 'Сайт'],
		street: ['Billing Street', 'Street Address', 'Address', 'Address 1: Street 1', 'Street', 'Адрес'],
		city: ['Billing City', 'City', 'Address 1: City', 'Город'],
		region: ['Billing State', 'State/Region', 'State', 'Region', 'Emirate', 'Address 1: State/Province', 'Province', 'Регион', 'Область'],
		postal_code: ['Billing Code', 'Billing Zip', 'Postal Code', 'Zip', 'Zipcode', 'Address 1: ZIP/Postal Code', 'Индекс'],
		country: ['Billing Country', 'Country/Region', 'Country', 'Address 1: Country/Region', 'Страна']
	},
	contacts: {
		id: ['Record ID', 'ID', 'Contact ID', 'Person ID'],
		name: ['Full Name', 'Contact name', 'Name', 'Person name', 'ФИО', 'Наименование'],
		first_name: ['First Name', 'Firstname', 'Имя'],
		last_name: ['Last Name', 'Lastname', 'Surname', 'Фамилия'],
		title: ['Title', 'Job Title', 'Position', 'Designation', 'Должность'],
		email: ['Email', 'E-mail', 'Emails', 'Email address', 'Work e-mail', 'Рабочий e-mail', 'Рабочий email'],
		phone: ['Phone', 'Phone Number', 'Mobile', 'Mobile Phone', 'Mobile Phone Number', 'Business Phone', 'Work', 'Work phone', 'Рабочий телефон', 'Мобильный телефон', 'Телефон'],
		account: ['Account ID', 'Company ID', 'Organization ID', 'Primary Associated Company ID', 'Associated Company IDs'],
		account_name: ['Account Name', 'Account', 'Company', 'Company Name', 'Organization', 'Associated Company', 'Компания'],
		street: ['Mailing Street', 'Street Address', 'Address', 'Address 1: Street 1', 'Street', 'Адрес'],
		city: ['Mailing City', 'City', 'Address 1: City', 'Город'],
		region: ['Mailing State', 'State/Region', 'State', 'Region', 'Address 1: State/Province'],
		postal_code: ['Mailing Zip', 'Mailing Code', 'Postal Code', 'Zip', 'Zipcode', 'Address 1: ZIP/Postal Code'],
		country: ['Mailing Country', 'Country/Region', 'Country', 'Address 1: Country/Region', 'Страна'],
		record_type: ['Type', 'Record type', 'Тип']
	},
	deals: {
		id: ['Record ID', 'ID', 'Deal ID', 'Opportunity ID'],
		title: ['Deal Name', 'Opportunity Name', 'Deal title', 'Title', 'Name', 'Topic', 'Lead title', 'Название сделки', 'Название'],
		account: ['Account ID', 'Company ID', 'Organization ID', 'Associated Company IDs'],
		account_name: ['Account Name', 'Account', 'Company', 'Company name', 'Organization', 'Organization name', 'Associated Company', 'Potential Customer', 'Sales account', 'Компания'],
		contact: ['Contact ID', 'Person ID', 'Associated Contact IDs'],
		contact_name: ['Contact Name', 'Contact', 'Contact person', 'Person', 'Associated Contact', 'Main contact', 'Контакт', 'Основной контакт'],
		amount: ['Amount', 'Value', 'Deal value', 'Est. revenue', 'Budget', 'Sale', 'Opportunity', 'Сумма', 'Бюджет'],
		currency: ['Currency', 'Currency code', 'Currency of Value', 'Валюта'],
		stage: ['Stage', 'Deal Stage', 'Sales Stage', 'Pipeline Phase', 'Status', 'Стадия сделки', 'Стадия', 'Этап', 'Статус'],
		status: ['Deal status', 'Status'],
		won: ['Won', 'Is Won', 'IsWon'],
		closed: ['Closed', 'Is Closed', 'IsClosed'],
		close_date: ['Close Date', 'Closing Date', 'Expected close date', 'Est. close date', 'Closed date', 'Closed at', 'Предполагаемая дата закрытия', 'Дата закрытия'],
		owner: ['Deal owner', 'Opportunity Owner', 'Owner', 'Sales owner', 'Responsible', 'Responsible person', 'Responsible user', 'Assigned to', 'Ответственный'],
		// Tried last: a file with one date column has it as `close_date`.
		closed_date: ['Won time', 'Lost time', 'Actual Close Date', 'Closed date', 'Closed at'],
		description: ['Description', 'Deal Description', 'Notes', 'Comments', 'Комментарий'],
		created: ['Create Date', 'Created Date', 'Created Time', 'Created On', 'Created at', 'Created', 'Add time', 'Дата создания']
	},
	notes: {
		id: ['Record ID', 'ID', 'Note ID', 'Activity ID'],
		kind: ['Activity Type', 'Type', 'Activity type', 'Тип'],
		subject: ['Subject', 'Title', 'Note Title', 'Call Title', 'Meeting name', 'Тема'],
		body: ['Note body', 'Note Content', 'Body', 'Description', 'Content', 'Notes', 'Note', 'Call notes', 'Comment', 'Текст'],
		date: ['Activity date', 'Date', 'Start DateTime', 'Created Time', 'Created Date', 'Created On', 'Created at', 'Add time', 'Дата'],
		owner: ['Owner', 'Activity assigned to', 'Activity created by', 'Note Owner', 'Created by', 'User', 'Assigned to', 'Ответственный'],
		account: ['Account ID', 'Company ID', 'Associated Company IDs', 'Organization ID'],
		account_name: ['Account Name', 'Company', 'Organization', 'Associated Company', 'Компания'],
		contact: ['Contact ID', 'Person ID', 'Associated Contact IDs'],
		contact_name: ['Contact Name', 'Contact', 'Person', 'Contact person', 'Associated Contact', 'Контакт'],
		deal: ['Deal ID', 'Opportunity ID', 'Associated Deal IDs'],
		deal_name: ['Deal', 'Deal Name', 'Associated Deal', 'Сделка'],
		parent: ['Parent ID', 'Related To ID'],
		parent_name: ['Related To', 'Regarding']
	},
	tasks: {
		id: ['Record ID', 'ID', 'Task ID', 'Activity ID'],
		kind: ['Activity Type', 'Task type', 'Type', 'Тип'],
		subject: ['Subject', 'Task Title', 'Title', 'Тема', 'Название'],
		body: ['Notes', 'Description', 'Note', 'Body', 'Task notes', 'Comment', 'Описание'],
		date: ['Due date', 'Due Date', 'Date', 'Deadline', 'Срок'],
		done: ['Task Status', 'Status', 'Done', 'Completed', 'Activity Status', 'Статус', 'Выполнено'],
		owner: ['Assigned to', 'Activity assigned to', 'Task Owner', 'Owner', 'Responsible', 'Responsible person', 'Assignted to', 'Ответственный'],
		account: ['Account ID', 'Company ID', 'Associated Company IDs', 'Organization ID'],
		account_name: ['Account Name', 'Company', 'Organization', 'Associated Company', 'Компания'],
		contact: ['Contact ID', 'Person ID', 'Associated Contact IDs'],
		contact_name: ['Contact Name', 'Contact', 'Person', 'Contact person', 'Associated Contact', 'Контакт'],
		deal: ['Deal ID', 'Opportunity ID', 'Associated Deal IDs'],
		deal_name: ['Deal', 'Deal Name', 'Associated Deal', 'Сделка'],
		parent: ['Parent ID', 'Related To ID'],
		parent_name: ['Related To', 'Regarding']
	},
	users: {
		id: ['ID', 'User ID', 'Record ID'],
		email: ['Email', 'E-mail'],
		name: ['Name', 'Full Name'],
		first_name: ['First Name'],
		last_name: ['Last Name']
	},
	stages: { id: ['ID', 'API Name'], name: ['Name', 'Label', 'Stage'], kind: ['Type', 'Kind'], won: ['Won', 'Is Won'], closed: ['Closed', 'Is Closed'] }
};

/** A file name rule: the kind it holds and, for activities, their kind when the file has no type column. */
type Rule = [RegExp, FileKind, string?];
type Preset = {
	date: DateFormat;
	/** Encoding of files that are not Unicode (`importers.ts` `decode`). */
	legacy: 'windows-1252' | 'windows-1251';
	files: Rule[];
	/** Only files matching a rule are read from a ZIP archive. */
	columns: Partial<Record<FileKind, Record<string, string[]>>>;
};

// Each app's own headers (docs/CRM-IMPORT.md lists what is confirmed and what still needs a real export).
export const PRESETS: Record<CrmSource, Preset> = {
	// Setup → Data Export: a ZIP of <Object>.csv with API field names; ISO-8859-1 unless UTF-8 was chosen.
	salesforce: {
		date: 'YMD',
		legacy: 'windows-1252',
		files: [
			[/^opportunitystage$/i, 'stages'],
			[/^account$/i, 'accounts'],
			[/^contact$/i, 'contacts'],
			[/^opportunity$/i, 'deals'],
			[/^task$/i, 'tasks'],
			[/^event$/i, 'notes', 'meeting'],
			[/^note$/i, 'notes', 'note'],
			[/^user$/i, 'users']
		],
		columns: {
			accounts: { id: ['Id'], name: ['Name'], phone: ['Phone'], website: ['Website'], street: ['BillingStreet'], city: ['BillingCity'], region: ['BillingState'], postal_code: ['BillingPostalCode'], country: ['BillingCountry'] },
			contacts: { id: ['Id'], first_name: ['FirstName'], last_name: ['LastName'], title: ['Title'], email: ['Email'], phone: ['Phone', 'MobilePhone'], account: ['AccountId'], street: ['MailingStreet'], city: ['MailingCity'], region: ['MailingState'], postal_code: ['MailingPostalCode'], country: ['MailingCountry'] },
			deals: { id: ['Id'], title: ['Name'], account: ['AccountId'], contact: ['ContactId'], amount: ['Amount'], currency: ['CurrencyIsoCode'], stage: ['StageName'], won: ['IsWon'], closed: ['IsClosed'], close_date: ['CloseDate'], owner: ['OwnerId'], description: ['Description'], created: ['CreatedDate'] },
			tasks: { id: ['Id'], kind: ['TaskSubtype'], subject: ['Subject'], body: ['Description'], date: ['ActivityDate'], done: ['IsClosed'], owner: ['OwnerId'], account: ['AccountId'], contact: ['WhoId'], parent: ['WhatId'] },
			notes: { id: ['Id'], subject: ['Subject', 'Title'], body: ['Description', 'Body'], date: ['ActivityDateTime', 'StartDateTime', 'ActivityDate', 'CreatedDate'], owner: ['OwnerId'], account: ['AccountId'], contact: ['WhoId'], parent: ['WhatId', 'ParentId'] },
			users: { id: ['Id'], email: ['Email'], name: ['Name'], first_name: ['FirstName'], last_name: ['LastName'] },
			stages: { id: ['ApiName'], name: ['MasterLabel'], won: ['IsWon'], closed: ['IsClosed'] }
		}
	},
	// Index page → Export (CSV or XLSX): property labels; associations as "Associated Company IDs" (";" between).
	hubspot: {
		date: 'YMD',
		legacy: 'windows-1252',
		files: [
			[/compan/i, 'accounts'],
			[/contact/i, 'contacts'],
			[/deal/i, 'deals'],
			[/task/i, 'tasks'],
			[/call/i, 'notes', 'call'],
			[/meeting/i, 'notes', 'meeting'],
			[/e-?mail/i, 'notes', 'email'],
			[/note|activit/i, 'notes', 'note']
		],
		columns: {
			accounts: { id: ['Record ID', 'Company ID'], name: ['Company name'], website: ['Company Domain Name', 'Website URL'] },
			contacts: { id: ['Record ID', 'Contact ID'], account: ['Primary Associated Company ID', 'Associated Company IDs'], account_name: ['Associated Company', 'Company Name'] },
			deals: { id: ['Record ID', 'Deal ID'], title: ['Deal Name'], stage: ['Deal Stage'], owner: ['Deal owner'], account: ['Associated Company IDs'], account_name: ['Associated Company'], contact: ['Associated Contact IDs'], contact_name: ['Associated Contact'] },
			tasks: { subject: ['Task Title'], body: ['Notes'], done: ['Task Status'], kind: ['Task type'], owner: ['Assigned to', 'Activity assigned to', 'Assignted to'] },
			notes: { body: ['Note body', 'Call notes', 'Meeting description', 'Email body'], date: ['Activity date'], owner: ['Activity assigned to', 'Activity created by'] }
		}
	},
	// Setup → Data Administration → Export, per module: field labels; lookups by name ("Account Name", "Related To").
	zoho: {
		date: 'DMY',
		legacy: 'windows-1252',
		files: [
			[/^accounts?(?![a-z])/i, 'accounts'],
			[/^contacts?(?![a-z])/i, 'contacts'],
			[/^(deals?|potentials?)(?![a-z])/i, 'deals'],
			[/^tasks?(?![a-z])/i, 'tasks'],
			[/^calls?(?![a-z])/i, 'tasks', 'call'],
			[/^(events?|meetings?)(?![a-z])/i, 'notes', 'meeting'],
			[/^notes?(?![a-z])/i, 'notes', 'note'],
			[/^users?(?![a-z])/i, 'users']
		],
		columns: {
			accounts: { id: ['Record Id'], name: ['Account Name'], postal_code: ['Billing Code'] },
			contacts: { id: ['Record Id'], account_name: ['Account Name'], account: ['Account Name.id', 'Account ID'], postal_code: ['Mailing Zip'] },
			deals: { id: ['Record Id'], title: ['Deal Name'], account_name: ['Account Name'], contact_name: ['Contact Name'], close_date: ['Closing Date'], owner: ['Deal Owner'], created: ['Created Time'] },
			tasks: { id: ['Record Id'], subject: ['Subject'], date: ['Due Date', 'Call Start Time'], done: ['Status', 'Call Status'], owner: ['Task Owner', 'Call Owner'], contact_name: ['Contact Name'], parent_name: ['Related To'] },
			notes: { id: ['Record Id'], subject: ['Note Title', 'Event Title', 'Subject'], body: ['Note Content', 'Description'], date: ['Start DateTime', 'Created Time'], owner: ['Note Owner', 'Event Owner', 'Owner'], parent: ['Parent ID', 'Parent Id'], parent_name: ['Related To'] }
		}
	},
	// Tools → Export data (CSV or XLSX): "Entity - Field" headers in the account's language; links by name.
	pipedrive: {
		date: 'YMD',
		legacy: 'windows-1252',
		files: [
			[/organi[sz]ation/i, 'accounts'],
			[/people|person/i, 'contacts'],
			[/deal/i, 'deals'],
			[/activit/i, 'tasks'],
			[/note/i, 'notes', 'note']
		],
		columns: {
			accounts: { id: ['Organization - ID'], name: ['Organization - Name'], street: ['Organization - Address', 'Organization - Full/combined address of Address'], city: ['Organization - City/town/village/locality of Address'], country: ['Organization - Country of Address'], postal_code: ['Organization - ZIP/Postal code of Address'] },
			contacts: { id: ['Person - ID'], name: ['Person - Name'], first_name: ['Person - First name'], last_name: ['Person - Last name'], email: ['Person - Email', 'Person - Email - Work', 'Person - Email - Other'], phone: ['Person - Phone', 'Person - Phone - Work', 'Person - Phone - Mobile'], title: ['Person - Job title'], account_name: ['Person - Organization', 'Organization - Name'], account: ['Person - Organization ID'] },
			deals: { id: ['Deal - ID'], title: ['Deal - Title'], amount: ['Deal - Value'], currency: ['Deal - Currency', 'Deal - Currency of Value'], stage: ['Deal - Stage'], status: ['Deal - Status'], owner: ['Deal - Owner'], close_date: ['Deal - Expected close date', 'Deal - Won time', 'Deal - Lost time'], closed_date: ['Deal - Won time', 'Deal - Lost time'], account_name: ['Deal - Organization', 'Organization - Name'], contact_name: ['Deal - Contact person', 'Person - Name'], created: ['Deal - Deal created', 'Deal - Add time'] },
			tasks: { id: ['Activity - ID'], subject: ['Activity - Subject'], kind: ['Activity - Type'], date: ['Activity - Due date'], done: ['Activity - Done'], owner: ['Activity - Assigned to user', 'Activity - Owner'], body: ['Activity - Note'], deal_name: ['Activity - Deal', 'Deal - Title'], account_name: ['Activity - Organization', 'Organization - Name'], contact_name: ['Activity - Contact person', 'Activity - Person', 'Person - Name'] },
			notes: { id: ['Note - ID'], body: ['Note - Content'], date: ['Note - Add time', 'Note - Date'], owner: ['Note - User', 'Note - Author'], deal_name: ['Note - Deal', 'Deal - Title'], account_name: ['Note - Organization', 'Organization - Name'], contact_name: ['Note - Person', 'Note - Contact person', 'Person - Name'] }
		}
	},
	// Export to Excel from a view: display names, the row id in the hidden "(Do Not Modify) <Table>" column,
	// lookups by name only.
	dynamics: {
		date: 'DMY',
		legacy: 'windows-1252',
		files: [
			[/account/i, 'accounts'],
			[/contact/i, 'contacts'],
			[/opportunit/i, 'deals'],
			[/task|activit|phone call|appointment/i, 'tasks']
		],
		columns: {
			accounts: { id: ['(Do Not Modify) Account'], name: ['Account Name'], phone: ['Main Phone'], email: ['Email'] },
			contacts: { id: ['(Do Not Modify) Contact'], name: ['Full Name'], account_name: ['Company Name'], phone: ['Business Phone', 'Mobile Phone'], title: ['Job Title'] },
			deals: { id: ['(Do Not Modify) Opportunity'], title: ['Topic'], account_name: ['Potential Customer', 'Account'], contact_name: ['Contact'], amount: ['Est. revenue', 'Actual Revenue'], close_date: ['Est. close date', 'Actual Close Date'], status: ['Status'], stage: ['Sales Stage', 'Pipeline Phase'], owner: ['Owner'], created: ['Created On'] },
			tasks: { id: ['(Do Not Modify) Task', '(Do Not Modify) Activity', '(Do Not Modify) Phone Call', '(Do Not Modify) Appointment'], kind: ['Activity Type'], subject: ['Subject'], date: ['Due Date', 'Actual End', 'Start Time'], done: ['Activity Status'], owner: ['Owner'], parent_name: ['Regarding'], body: ['Description'] }
		}
	},
	// Admin Settings → Export data (emailed ZIP of CSVs); headers are the field labels (to check on a real export).
	freshsales: {
		date: 'DMY',
		legacy: 'windows-1252',
		files: [
			[/account/i, 'accounts'],
			[/contact/i, 'contacts'],
			[/deal/i, 'deals'],
			[/task/i, 'tasks'],
			[/appointment|activit/i, 'notes', 'meeting'],
			[/user/i, 'users']
		],
		columns: {
			accounts: { name: ['Name', 'Account name'] },
			contacts: { email: ['Emails', 'Email'], phone: ['Mobile', 'Work'], account_name: ['Account', 'Sales accounts', 'Accounts'] },
			deals: { title: ['Name', 'Deal name'], amount: ['Deal value', 'Amount'], stage: ['Deal stage'], close_date: ['Closed date', 'Expected close date'], account_name: ['Account', 'Sales account'], owner: ['Sales owner', 'Owner'] },
			tasks: { subject: ['Title'], kind: ['Task type'], owner: ['Owner', 'Sales owner'], parent_name: ['Related to'] }
		}
	},
	// List view → CSV or Excel (an HTML table saved as .xls): column titles in the portal's language.
	bitrix24: {
		date: 'DMY',
		legacy: 'windows-1251',
		files: [
			[/compan|компан/i, 'accounts'],
			[/contact|контакт/i, 'contacts'],
			[/deal|сделк/i, 'deals'],
			[/activit|task|дел[ао]|задач/i, 'tasks']
		],
		columns: {
			accounts: { name: ['Company name', 'Название компании'] },
			contacts: { account_name: ['Company', 'Компания'] },
			deals: { title: ['Deal name', 'Название сделки'], stage: ['Stage', 'Deal Stage', 'Стадия сделки'], owner: ['Responsible person', 'Responsible', 'Ответственный'], account_name: ['Company', 'Компания'], contact_name: ['Contact', 'Контакт'] }
		}
	},
	// Pipeline or list → Export (CSV or Excel), in the account's language; contacts and companies can share a file.
	kommo: {
		date: 'DMY',
		legacy: 'windows-1251',
		files: [
			[/lead|deal|сделк/i, 'deals'],
			[/compan|компан/i, 'accounts'],
			[/contact|контакт/i, 'contacts']
		],
		columns: {
			deals: { title: ['Lead title', 'Lead name', 'Название сделки', 'Name'], amount: ['Budget', 'Sale', 'Бюджет'], stage: ['Status', 'Stage', 'Этап сделки', 'Статус'], owner: ['Responsible user', 'Ответственный'], account_name: ['Company', 'Компания'], contact_name: ['Main contact', 'Основной контакт'], close_date: ['Closed at', 'Дата закрытия'], created: ['Created at', 'Дата создания'] },
			contacts: { name: ['Name', 'Full name', 'Наименование'], account_name: ['Company', 'Компания', 'Компания контакта'], record_type: ['Type', 'Тип'] },
			accounts: { name: ['Name', 'Company name', 'Наименование'] }
		}
	},
	other: { date: 'DMY', legacy: 'windows-1252', files: [], columns: {} }
};

export type Mapping = Record<string, number>; // field → column, -1 = not in the file
/** `alt`: other columns that fit a field, read when its column is empty on a row (Phone empty, MobilePhone filled). */
export type CrmFile = { name: string; csv: Csv; kind: FileKind | 'skip'; activity: string; mapping: Mapping; alt: Record<string, number[]> };

const base = (name: string) => name.replace(/^.*[\\/]/, '').replace(/\.[^.]+$/, '');

/** Columns whose header is one of a field's names (the preset's first, then the common ones), in that order. */
function candidates(source: CrmSource, kind: FileKind, field: string, keys: string[]): number[] {
	const names = [...(PRESETS[source].columns[kind]?.[field] ?? []), ...(COMMON[kind][field] ?? [])].map(hkey);
	return [...new Set(names.flatMap((n) => keys.flatMap((k, i) => (k === n ? [i] : []))))];
}

/** Each field's column: its first candidate no earlier field took; the other free candidates as `alt`. */
export function mapColumns(source: CrmSource, kind: FileKind, headers: string[]): { mapping: Mapping; alt: Record<string, number[]> } {
	const keys = headers.map(hkey);
	const used = new Set<number>();
	const mapping: Mapping = {};
	const all: Record<string, number[]> = {};
	for (const field of FIELDS[kind]) {
		all[field] = candidates(source, kind, field, keys);
		mapping[field] = all[field]!.find((i) => !used.has(i)) ?? -1;
		if (mapping[field]! >= 0) used.add(mapping[field]!);
	}
	const alt = Object.fromEntries(Object.entries(all).map(([f, list]) => [f, list.filter((i) => !used.has(i))]));
	return { mapping, alt };
}

// What a file of each kind must have to be recognised by its columns.
const SIGNATURE: Record<FileKind, string[]> = {
	accounts: ['name', 'website', 'street', 'city', 'phone'],
	contacts: ['first_name', 'last_name', 'email', 'title', 'account_name', 'account'],
	deals: ['title', 'stage', 'amount', 'close_date'],
	notes: ['body', 'date', 'parent', 'parent_name'],
	tasks: ['subject', 'date', 'done'],
	users: ['email', 'name'],
	stages: ['won', 'closed']
};

/** What a file holds: by the preset's file names, else by its columns. */
export function detectKind(source: CrmSource, name: string, headers: string[]): { kind: FileKind | 'skip'; activity: string } {
	const rule = PRESETS[source].files.find(([re]) => re.test(base(name)));
	if (rule) return { kind: rule[1], activity: rule[2] ?? (rule[1] === 'tasks' ? 'task' : 'note') };
	let best: FileKind | 'skip' = 'skip';
	let score = 1;
	for (const kind of FILE_KINDS) {
		const m = mapColumns(source, kind, headers).mapping;
		const s = SIGNATURE[kind].filter((f) => m[f] >= 0).length;
		if (s > score) [best, score] = [kind, s];
	}
	return { kind: best, activity: best === 'tasks' ? 'task' : 'note' };
}

/** An HTML table (Bitrix24's "Excel" export is one, saved as .xls) as rows of text. */
export function readHtmlTable(html: string): Csv {
	const rows = [...elements(html, 'tr')].map(([, tr], i) => ({
		line: i + 1,
		// [^<>]: a run of "<" without ">" must not make every one of them rescan the cell.
		cells: [...elements(tr, 't[dh]')].map(([, td]) => xmlText(td.replace(/<br\s*\/?>/gi, '\n').replace(/<[^<>]+>/g, '')).trim())
	}));
	const filled = rows.filter((r) => r.cells.some((c) => c));
	const [head, ...rest] = filled;
	return { headers: (head?.cells ?? []).map((h) => h.trim()), rows: rest };
}

/** The tables in a file the user picked: a CSV, an XLSX, an HTML ".xls", or the CSVs of a ZIP archive that the preset knows. */
export async function readFile(name: string, buf: ArrayBuffer, source: CrmSource): Promise<{ name: string; csv: Csv }[]> {
	const preset = PRESETS[source];
	if (/\.zip$/i.test(name)) {
		const known = (n: string) => /\.csv$/i.test(n) && (!preset.files.length || preset.files.some(([re]) => re.test(base(n))));
		const raw = await unzip(buf, known, (bytes) => decode(bytes, preset.legacy));
		return [...raw].map(([n, text]) => ({ name: n.replace(/^.*\//, ''), csv: parseCsv(text) }));
	}
	if (/\.xlsx$/i.test(name)) return [{ name, csv: await readXlsx(buf) }];
	const text = decode(new Uint8Array(buf), preset.legacy);
	if (/^\s*(<!doctype|<html|<meta|<table)/i.test(text)) return [{ name, csv: readHtmlTable(text) }];
	return [{ name, csv: parseCsv(text) }];
}

export function crmFile(source: CrmSource, name: string, csv: Csv): CrmFile {
	const { kind, activity } = detectKind(source, name, csv.headers);
	return { name, csv, kind, activity, ...(kind === 'skip' ? { mapping: {}, alt: {} } : mapColumns(source, kind, csv.headers)) };
}

// --- Rows → bundle ----------------------------------------------------------------------------------

type Row = Record<string, string>;
export type Bundle = {
	accounts: Row[];
	contacts: Row[];
	deals: Row[];
	notes: Record<string, string | boolean>[];
	tasks: Record<string, string | boolean>[];
	users: Row[];
	stages: Row[];
};

const YES = /^(true|yes|y|1|done|completed?|closed|finished|won|выполнено|выполнена|да|завершена?|نعم|مكتمل)$/i;
export const truthy = (s: string) => YES.test(s.trim());

const CURRENCIES = ['AED', 'USD', 'EUR', 'GBP', 'SAR', 'QAR', 'OMR', 'KWD', 'BHD', 'INR', 'PKR', 'EGP', 'JPY', 'CNY', 'CHF', 'CAD', 'AUD', 'RUB', 'TRY', 'SGD'];
let currencyNames: Map<string, string> | null = null;
/** ISO code from a code or an English name (Dynamics writes "US Dollar"). */
export function currencyCode(raw: string): string {
	const s = raw.trim();
	if (/^[A-Za-z]{3}$/.test(s)) return s.toUpperCase();
	currencyNames ??= new Map(CURRENCIES.map((c) => [hkey(new Intl.DisplayNames(['en'], { type: 'currency' }).of(c) ?? c), c]));
	return currencyNames.get(hkey(s)) ?? (/dirham/i.test(s) ? 'AED' : s);
}

/** A date to YYYY-MM-DD, a timestamp kept as it is (the server reads RFC 3339), anything else left for the server to refuse. */
function day(s: string, fmt: DateFormat | ''): string {
	if (!s) return '';
	if (/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}/.test(s)) return s;
	return excelDate(s) ?? normDate(s, fmt) ?? s;
}

/** Deal status from a status column (Pipedrive, Dynamics) or Salesforce's IsWon / IsClosed. */
function status(r: Row): string {
	const s = (r.status ?? '').toLowerCase();
	if (/won|выигран|успешн/.test(s)) return 'won';
	if (/lost|проигран|закрыт|cancel/.test(s)) return 'lost';
	if (/open|открыт|в работе/.test(s)) return 'open';
	if (r.won && truthy(r.won)) return 'won';
	if (r.closed && truthy(r.closed)) return 'lost';
	return r.closed ? 'open' : '';
}

/** The first id of a "1;2;3" list (HubSpot's associations). */
const first = (s: string) => s.split(/[;,]/)[0]!.trim();

/** The date cells `toBundle` reads, for `dateOrder`: the files of one app write dates one way. */
export const bundleDates = (files: CrmFile[]): string[] =>
	files.flatMap((f) => (f.kind === 'skip' ? [] : columnCells(f.csv.rows, ['close_date', 'closed_date', 'created', 'date'].flatMap((k) => [f.mapping[k] ?? -1, ...(f.alt[k] ?? [])]))));

/** Every row of the files as the bundle POST /crm/import takes. Columns not mapped are left out. */
export function toBundle(files: CrmFile[], fmt: DateFormat | ''): Bundle {
	const out: Bundle = { accounts: [], contacts: [], deals: [], notes: [], tasks: [], users: [], stages: [] };
	for (const f of files) {
		if (f.kind === 'skip') continue;
		const kind = f.kind;
		for (const { cells } of f.csv.rows) {
			const r: Row = {};
			for (const field of FIELDS[kind]) {
				const cols = [f.mapping[field] ?? -1, ...(f.alt[field] ?? [])].filter((i) => i >= 0);
				const v = cols.map((i) => (cells[i] ?? '').trim()).find(Boolean);
				if (v) r[field] = v;
			}
			if (!Object.keys(r).length) continue;
			for (const l of ['account', 'contact', 'deal', 'parent']) if (r[l]) r[l] = first(r[l]);
			if (r.country) r.country = countryCode(r.country) ?? r.country;
			if (kind === 'accounts') out.accounts.push(r);
			else if (kind === 'contacts') {
				const { record_type, ...c } = r;
				// Kommo exports contacts and companies in one list.
				if (record_type && /compan|компан|organi[sz]ation/i.test(record_type)) out.accounts.push({ ...c, name: c.name ?? '' });
				else out.contacts.push(c);
			} else if (kind === 'deals') {
				const { won: _w, closed: _c, ...d } = r;
				const st = status(r);
				if (st) d.status = st;
				else delete d.status;
				if (d.amount) d.amount = normDecimal(d.amount) ?? INVALID_CELL;
				if (d.currency) d.currency = currencyCode(d.currency);
				// Without an expected day, the day it closed: what a row without an id is known by at the next import.
				d.close_date ??= d.closed_date ?? '';
				for (const k of ['close_date', 'closed_date', 'created'] as const) if (d[k]) d[k] = day(d[k]!, fmt);
				if (!d.close_date) delete d.close_date;
				out.deals.push(d);
			} else if (kind === 'notes' || kind === 'tasks') {
				const a: Record<string, string | boolean> = { ...r, kind: r.kind ?? f.activity };
				if (r.date) a.date = day(r.date, fmt);
				if (kind === 'tasks') a.done = r.done ? truthy(r.done) : f.activity !== 'task';
				out[kind].push(a);
			} else if (kind === 'users') {
				const { first_name, last_name, ...u } = r;
				u.name ??= [first_name, last_name].filter(Boolean).join(' ');
				out.users.push(u);
			} else {
				const { won, closed, ...s } = r;
				s.kind ??= won && truthy(won) ? 'won' : closed && truthy(closed) ? 'lost' : closed ? 'open' : '';
				out.stages.push(s);
			}
		}
	}
	return out;
}

/** What a bundle holds, per kind. */
export const counts = (b: Bundle) => Object.fromEntries(Object.entries(b).map(([k, v]) => [k, v.length])) as Record<keyof Bundle, number>;

/** shortcut: one request carries the whole bundle (the server takes 8 MB); bigger CRMs import their files in
 * turns (companies and contacts first), which links later files through the source ids already imported. */
export const TOO_BIG = 7_500_000;

// --- API types ---------------------------------------------------------------------------------------

export type ImportReport = {
	source: CrmSource;
	missing_currency: number;
	currencies: string[];
	counts: Record<'customers' | 'customers_matched' | 'contacts' | 'deals' | 'notes' | 'tasks' | 'already', number>;
	stages: { source: string; kind: string; deals: number; suggested: string; target: string }[];
	owners: { source: string; label: string; records: number; suggested: string | null; target: string | null }[];
	pipeline: { id: string; name: string; kind: string }[];
	members: { id: string; name: string; email: string }[];
	problems: { code: string; count: number }[];
};
export type ImportJob = { id: string; source: CrmSource; status: 'connecting' | 'fetching' | 'ready' | 'done' | 'failed'; error: string | null; counts: Record<string, number> | null; result: Record<string, number> | null };
export type ImportOverview = { unscoped?: Record<string, number>; apis: CrmSource[]; redirect_uri: string; current: { id: string; source: CrmSource; status: ImportJob['status'] } | null; imported: Record<string, number> };
