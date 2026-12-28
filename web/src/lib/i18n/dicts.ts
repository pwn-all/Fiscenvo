// Every string of the app: English, Arabic (complete), and each feature's module merged in. Plain TypeScript
// (no runes) so self-checks can import it.
import { en as coreEn } from './en.ts';
import { ar as coreAr } from './ar.ts';
// Each feature keeps its strings in its own file.
import * as assets from './modules/assets.ts';
import * as ledger from './modules/ledger.ts';
import * as items from './modules/items.ts';
import * as inventory from './modules/inventory.ts';
import * as sales from './modules/sales.ts';
import * as bank from './modules/bank.ts';
import * as payroll from './modules/payroll.ts';
import * as inbound from './modules/inbound.ts';
import * as passkeys from './modules/passkeys.ts';
import * as integrations from './modules/integrations.ts';
import * as voice from './modules/voice.ts';
import * as reporting from './modules/reporting.ts';
import * as projects from './modules/projects.ts';
import * as purchasing from './modules/purchasing.ts';
import * as bills from './modules/bills.ts';
import * as residency from './modules/residency.ts';
import * as smtp from './modules/smtp.ts';
import * as migrate from './modules/migrate.ts';
import * as security from './modules/security.ts';
import * as mfa from './modules/mfa.ts';
import * as aiscope from './modules/aiscope.ts';
import * as messengers from './modules/messengers.ts';
import * as bankfeeds from './modules/bankfeeds.ts';
import * as bankpay from './modules/bankpay.ts';
import * as paybank from './modules/paybank.ts';
import * as bankevents from './modules/bankevents.ts';
import * as webhooks from './modules/webhooks.ts';
import * as practice from './modules/practice.ts';
import * as refusals from './modules/refusals.ts';
import * as payrollimport from './modules/payrollimport.ts';
import * as faf from './modules/faf.ts';
import * as crm from './modules/crm.ts';
import * as crmimport from './modules/crmimport.ts';
import * as forms from './modules/forms.ts';
import * as calls from './modules/calls.ts';
import * as outreach from './modules/outreach.ts';
import * as setup from './modules/setup.ts';
import * as reports from './modules/reports.ts';
import * as ctgroups from './modules/ctgroups.ts';
import * as plugins from './modules/plugins.ts';
import * as about from './modules/about.ts';
import * as history from './modules/history.ts';
import * as taxdocs from './modules/taxdocs.ts';
import * as pintae from './modules/pintae.ts';
import * as portal from './modules/portal.ts';
import * as claims from './modules/claims.ts';
import * as marketplaces from './modules/marketplaces.ts';
import * as excise from './modules/excise.ts';
import * as pos from './modules/pos.ts';
import * as printer from './modules/printer.ts';
import * as services from './modules/services.ts';
import * as onboarding from './modules/onboarding.ts';
import * as notify from './modules/notify.ts';
import * as access from './modules/access.ts';
import * as backup from './modules/backup.ts';
import * as vatrecovery from './modules/vatrecovery.ts';
import * as inputvat from './modules/inputvat.ts';
import * as vatreturn from './modules/vatreturn.ts';
import * as taxaccount from './modules/taxaccount.ts';
import * as audittrail from './modules/audittrail.ts';
import * as local from './modules/local.ts';
import * as fx from './modules/fx.ts';
import * as orders from './modules/orders.ts';
import * as money from './modules/money.ts';
import * as asp from './modules/asp.ts';
import * as suppliers from './modules/suppliers.ts';
import * as verification from './modules/verification.ts';
import * as attendance from './modules/attendance.ts';
import * as lots from './modules/lots.ts';
import * as people from './modules/people.ts';
import * as files from './modules/files.ts';
import * as customize from './modules/customize.ts';
import * as mandate from './modules/mandate.ts';
import * as vatrules from './modules/vatrules.ts';
import * as hrextras from './modules/hrextras.ts';
import * as einvextras from './modules/einvextras.ts';
import * as treasury from './modules/treasury.ts';
import * as receivables from './modules/receivables.ts';
import * as cheques from './modules/cheques.ts';
import * as workflows from './modules/workflows.ts';
import * as contracts from './modules/contracts.ts';
import * as pricing from './modules/pricing.ts';
import * as forecast from './modules/forecast.ts';
import * as dirham from './modules/dirham.ts';
import * as pintversions from './modules/pintversions.ts';
import * as subscriptions from './modules/subscriptions.ts';
import * as loyalty from './modules/loyalty.ts';
import * as directdebit from './modules/directdebit.ts';
import * as compliance from './modules/compliance.ts';
import * as vatgroup from './modules/vatgroup.ts';
import * as ctextras from './modules/ctextras.ts';
import * as integrity from './modules/integrity.ts';
import * as rd from './modules/rd.ts';
import * as statements from './modules/statements.ts';
import * as dimensions from './modules/dimensions.ts';
import * as ibancheck from './modules/ibancheck.ts';
import * as va from './modules/va.ts';
import * as theme from './modules/theme.ts';

export const en = {
	...coreEn,
	...assets.en,
	...ledger.en,
	...items.en,
	...inventory.en,
	...sales.en,
	...bank.en,
	...payroll.en,
	...inbound.en,
	...passkeys.en,
	...integrations.en,
	...voice.en,
	...reporting.en,
	...projects.en,
	...purchasing.en,
	...bills.en,
	...residency.en,
	...smtp.en,
	...bankfeeds.en,
	...bankpay.en,
	...paybank.en,
	...bankevents.en,
	...migrate.en,
	...security.en,
	...mfa.en,
	...aiscope.en,
	...messengers.en,
	...webhooks.en,
	...practice.en,
	...refusals.en,
	...payrollimport.en,
	...faf.en,
	...crm.en,
	...crmimport.en,
	...forms.en,
	...calls.en,
	...outreach.en,
	...setup.en,
	...reports.en,
	...ctgroups.en,
	...plugins.en,
	...about.en,
	...history.en,
	...taxdocs.en,
	...pintae.en,
	...portal.en,
	...claims.en,
	...excise.en,
	...pos.en,
	...printer.en,
	...services.en,
	...onboarding.en,
	...notify.en,
	...local.en,
	...marketplaces.en,
	...access.en,
	...backup.en,
	...vatrecovery.en,
	...inputvat.en,
	...vatreturn.en,
	...taxaccount.en,
	...audittrail.en,
	...fx.en,
	...orders.en,
	...money.en,
	...asp.en,
	...suppliers.en,
	...verification.en,
	...attendance.en,
	...lots.en,
	...people.en,
	...files.en,
	...customize.en,
	...mandate.en,
	...vatrules.en,
	...hrextras.en,
	...einvextras.en,
	...treasury.en,
	...receivables.en,
	...cheques.en,
	...workflows.en,
	...contracts.en,
	...pricing.en,
	...forecast.en,
	...dirham.en,
	...pintversions.en,
	...subscriptions.en,
	...loyalty.en,
	...directdebit.en,
	...compliance.en,
	...vatgroup.en,
	...ctextras.en,
	...integrity.en,
	...rd.en,
	...statements.en,
	...dimensions.en,
	...ibancheck.en,
	...va.en,
	...theme.en,
};

export type Locale = 'en' | 'ar' | 'ru' | 'zh' | 'hi' | 'es';
export const LOCALES: Locale[] = ['en', 'ar', 'ru', 'zh', 'hi', 'es'];
export type Key = keyof typeof en;

export const ar: Record<Key, string> = {
	...coreAr,
	...assets.ar,
	...ledger.ar,
	...items.ar,
	...inventory.ar,
	...sales.ar,
	...bank.ar,
	...payroll.ar,
	...inbound.ar,
	...passkeys.ar,
	...integrations.ar,
	...voice.ar,
	...reporting.ar,
	...projects.ar,
	...purchasing.ar,
	...bills.ar,
	...residency.ar,
	...smtp.ar,
	...bankfeeds.ar,
	...bankpay.ar,
	...paybank.ar,
	...bankevents.ar,
	...migrate.ar,
	...security.ar,
	...mfa.ar,
	...aiscope.ar,
	...messengers.ar,
	...webhooks.ar,
	...practice.ar,
	...refusals.ar,
	...payrollimport.ar,
	...faf.ar,
	...crm.ar,
	...crmimport.ar,
	...forms.ar,
	...calls.ar,
	...outreach.ar,
	...setup.ar,
	...reports.ar,
	...ctgroups.ar,
	...plugins.ar,
	...about.ar,
	...history.ar,
	...taxdocs.ar,
	...pintae.ar,
	...portal.ar,
	...claims.ar,
	...excise.ar,
	...pos.ar,
	...printer.ar,
	...services.ar,
	...onboarding.ar,
	...notify.ar,
	...local.ar,
	...marketplaces.ar,
	...access.ar,
	...backup.ar,
	...vatrecovery.ar,
	...inputvat.ar,
	...vatreturn.ar,
	...taxaccount.ar,
	...audittrail.ar,
	...fx.ar,
	...orders.ar,
	...money.ar,
	...asp.ar,
	...suppliers.ar,
	...verification.ar,
	...attendance.ar,
	...lots.ar,
	...people.ar,
	...files.ar,
	...customize.ar,
	...mandate.ar,
	...vatrules.ar,
	...hrextras.ar,
	...einvextras.ar,
	...treasury.ar,
	...receivables.ar,
	...cheques.ar,
	...workflows.ar,
	...contracts.ar,
	...pricing.ar,
	...forecast.ar,
	...dirham.ar,
	...pintversions.ar,
	...subscriptions.ar,
	...loyalty.ar,
	...directdebit.ar,
	...compliance.ar,
	...vatgroup.ar,
	...ctextras.ar,
	...integrity.ar,
	...rd.ar,
	...statements.ar,
	...dimensions.ar,
	...ibancheck.ar,
	...va.ar,
	...theme.ar,
};
