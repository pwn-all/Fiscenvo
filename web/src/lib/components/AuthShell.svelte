<script lang="ts">
	import type { Snippet } from 'svelte';
	import { t } from '#lib/i18n/index.svelte.ts';
	import Mark from './Mark.svelte';
	import LangSwitch from './LangSwitch.svelte';

	let { title, sub, children, footer }: { title: string; sub?: string; children: Snippet; footer?: Snippet } = $props();
</script>

<div class="shell">
	<header class="row between">
		<a href="/" class="brand row"><Mark size={30} /><strong>{t('app.name')}</strong></a>
		<LangSwitch compact />
	</header>
	<main class="center">
		<div class="card auth">
			<div class="stack tight head">
				<h1>{title}</h1>
				{#if sub}<p class="muted">{sub}</p>{/if}
			</div>
			{@render children()}
		</div>
		{#if footer}<div class="foot">{@render footer()}</div>{/if}
	</main>
</div>

<style>
	.shell {
		min-height: 100dvh;
		display: flex;
		flex-direction: column;
		padding: var(--s2);
		/* The brand backdrop: an ice-blue sky fading into ink. */
		background:
			radial-gradient(1000px 560px at 50% -120px, rgb(188 225 255 / 0.28), transparent 70%),
			radial-gradient(600px 400px at 85% 10%, rgb(142 197 247 / 0.12), transparent 70%);
	}
	.brand {
		color: var(--text);
		gap: 10px;
		text-decoration: none;
	}
	.center {
		flex: 1;
		display: flex;
		flex-direction: column;
		align-items: center;
		justify-content: center;
		gap: var(--s2);
		padding-block: var(--s4);
	}
	.auth {
		width: min(440px, 100%);
		box-shadow: 0 40px 80px -40px rgb(0 0 0 / 0.8);
		animation: rise 0.6s var(--ease) both;
	}
	.head {
		margin-block-end: var(--s3);
	}
	.foot {
		color: var(--muted);
		font-size: 0.92rem;
		text-align: center;
	}
</style>
