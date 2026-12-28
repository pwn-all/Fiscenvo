// AI outreach campaigns (docs/OUTREACH.md): shapes returned by /api/companies/{cid}/outreach.
export const GOALS = ['collect_overdue', 'book_meeting', 'renew_contract', 'qualify_lead', 're_engage', 'custom'] as const;
export type Goal = (typeof GOALS)[number];
export type Channel = 'email' | 'call';
export type Step = { channel: Channel; delay_days: number };

export type CampaignInput = {
	name: string;
	goal: Goal;
	goal_text: string | null;
	steps: Step[];
	language: 'auto' | 'en' | 'ar';
	tone: string;
	signature: string | null;
	max_touches: number;
	send_from: number;
	send_until: number;
	end_date: string | null;
	mode: 'approve' | 'auto';
	overdue_days: number | null;
};

export type Results = {
	targets: number;
	states: Record<string, number>;
	outcomes: Record<string, number>;
	converted: number;
	conversion: number;
};

export type Target = {
	id: string;
	customer_id: string;
	deal_id: string | null;
	customer_name: string | null;
	state: 'pending' | 'contacted' | 'replied' | 'outcome' | 'done';
	outcome: string | null;
	step: number;
	touches: number;
	next_at: string | null;
	last_error: string | null;
	promised_date: string | null;
	summary: string | null;
};

export type Campaign = CampaignInput & {
	updated_at?: string;
	id: string;
	status: 'draft' | 'active' | 'paused' | 'ended';
	created_at: string;
	results: Results;
	targets?: Target[];
};

export type Message = {
	id: string;
	target_id: string;
	direction: 'out' | 'in';
	channel: Channel;
	status: string;
	step: number | null;
	created_at: string;
	to: string | null;
	from: string | null;
	subject: string | null;
	body: string;
	outcome: string | null;
	detail: { summary?: string; date?: string | null } | null;
	call_id: string | null;
	error: string | null;
	customer_name?: string | null;
	campaign_id?: string;
	campaign_name?: string;
};

export type Contact = {
	do_not_contact: boolean;
	dncr: boolean;
	call_consent: boolean;
	email_opt_out: boolean;
	call_rejected: boolean;
};

export type Conversation = Omit<Target, 'deal_id' | 'step'> & { campaign_id: string; contact: Contact; messages: Message[] };

export type AgentStatus = {
	available: boolean;
	enabled: boolean;
	enabled_by: string | null;
	enabled_at: string | null;
	ai_enabled: boolean;
	mailbox: boolean;
	consent_version: number;
};

export function blankCampaign(): CampaignInput {
	return {
		name: '',
		goal: 'collect_overdue',
		goal_text: null,
		steps: [
			{ channel: 'email', delay_days: 0 },
			{ channel: 'email', delay_days: 5 }
		],
		language: 'auto',
		tone: 'polite and professional',
		signature: null,
		max_touches: 3,
		send_from: 8,
		send_until: 20,
		end_date: null,
		mode: 'approve',
		overdue_days: null
	};
}
