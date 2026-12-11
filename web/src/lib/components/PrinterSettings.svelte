<script lang="ts">
	// This device's receipt printer (docs/POS.md, "Printing"): the system print dialog, or a thermal printer driven
	// directly over WebUSB or Web Serial. Kept in this browser only; nothing is sent to the server.
	import { t } from '#lib/i18n/index.svelte.ts';
	import { toast } from '#lib/state.svelte.ts';
	import { DOTS } from '#lib/escpos.ts';
	import { connectPrinter, loadPrinter, printerName, printTest, savePrinter, supports, type PrinterSettings } from '#lib/printer.ts';
	import Picker, { type PickerOption } from './Picker.svelte';

	let { cid }: { cid: string } = $props();

	let s = $derived(loadPrinter(cid));
	const can = supports();
	/** The connected printer's name ('' when it has none), null when not connected. */
	let name = $state<string | null>(null);
	let busy = $state(false);

	const transports = $derived<PickerOption[]>([
		{ value: 'dialog', label: t('printer.dialog'), hint: t('printer.dialog_hint') },
		...(can.usb ? [{ value: 'usb', label: t('printer.usb'), hint: t('printer.usb_hint') }] : []),
		...(can.serial ? [{ value: 'serial', label: t('printer.serial'), hint: t('printer.serial_hint') }] : [])
	]);
	const widths = $derived(([80, 58] as const).map((w) => ({ value: String(w), label: t('printer.mm', { n: w }), hint: t('printer.dots', { n: DOTS[w] }) })));
	const bauds = [9600, 19200, 38400, 57600, 115200].map((b) => ({ value: String(b), label: String(b) }));

	const refresh = async () => (name = await printerName(cid));
	$effect(() => void refresh());

	function change(patch: Partial<PrinterSettings>) {
		s = { ...s, ...patch };
		savePrinter(cid, s);
		if ('transport' in patch || 'baudRate' in patch) refresh();
	}

	async function connect() {
		busy = true;
		try {
			if (await connectPrinter(cid, s.transport as 'usb' | 'serial')) s = loadPrinter(cid);
		} catch (e) {
			console.warn('printer:', e);
			toast(t('printer.failed'), 'err');
		}
		await refresh();
		busy = false;
	}

	async function test() {
		busy = true;
		const ok = await printTest(cid);
		toast(t(ok ? 'printer.test_sent' : 'printer.failed'), ok ? 'ok' : 'err');
		await refresh();
		busy = false;
	}
</script>

<section class="stack printer" aria-labelledby="printer-title">
	<h3 id="printer-title">{t('printer.title')}</h3>
	<p class="small muted">{t('printer.intro')}</p>

	<Picker
		id="printer-transport"
		label={t('printer.connection')}
		value={s.transport}
		options={transports}
		hint={can.usb || can.serial ? t('printer.browsers') : t('printer.unsupported')}
		onchange={(v) => change({ transport: v as PrinterSettings['transport'] })}
	/>

	{#if s.transport !== 'dialog'}
		<div class="grid c2">
			<Picker id="printer-width" label={t('printer.width')} value={String(s.width)} options={widths} onchange={(v) => change({ width: v === '58' ? 58 : 80 })} />
			{#if s.transport === 'serial'}
				<Picker id="printer-baud" label={t('printer.baud')} value={String(s.baudRate)} options={bauds} hint={t('printer.baud_hint')} onchange={(v) => change({ baudRate: Number(v) })} />
			{/if}
		</div>
	{/if}

	<div class="stack tight">
		<label class="check"><input type="checkbox" checked={s.autoPrint} onchange={(e) => change({ autoPrint: e.currentTarget.checked })} /><span>{t('printer.auto_print')}</span></label>
		{#if s.transport !== 'dialog'}
			<label class="check">
				<input type="checkbox" checked={s.drawer} onchange={(e) => change({ drawer: e.currentTarget.checked })} />
				<span class="two"><span>{t('printer.drawer')}</span><span class="hint">{t('printer.drawer_hint')}</span></span>
			</label>
		{/if}
	</div>

	{#if s.transport === 'dialog'}
		<p class="small muted" role="status">{t('printer.status_dialog')}</p>
	{:else}
		<div class="row" role="status">
			{#if name !== null}
				<span class="badge ok">{t('printer.connected')}</span>
				{#if name}<span class="small" dir="ltr">{name}</span>{/if}
			{:else}
				<span class="badge warn">{t('printer.not_connected')}</span>
				<span class="small muted">{t('printer.connect_hint')}</span>
			{/if}
		</div>
		<div class="row">
			<button type="button" class="btn {name === null ? 'primary' : ''}" disabled={busy} onclick={connect}>
				{name === null ? t('printer.connect') : t('printer.reconnect')}
			</button>
			<button type="button" class="btn" disabled={busy || name === null} onclick={test}>{t('printer.test')}</button>
		</div>
	{/if}
</section>

<style>
	h3 {
		font-size: 1.05rem;
	}
	.two {
		display: flex;
		flex-direction: column;
		gap: 2px;
		padding-block: 6px;
	}
</style>
