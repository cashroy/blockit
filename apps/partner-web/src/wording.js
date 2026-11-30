// Self mode (accountability partner) vs Parent mode wording. The device's
// mode decides; the pairing role follows it.

export function wording(mode) {
  if (mode === 'parent') {
    return {
      mode: 'parent',
      tag: 'Parent mode',
      you: 'parent',
      them: 'your child',
      Them: 'Your child',
      their: "your child's",
      Their: "Your child's",
      pairHint: "Open block it. on your child's PC, go to Partner, and tap \"Show a pairing code\".",
      displayHint: 'How you appear on their block card, e.g. "Mum" or "Dad".',
      tokenHint: 'Give this to your child only if you want block it. removed. It works once.',
      resetHint: 'Their block it. password becomes this. Tell them, then they can change it.',
      requests: 'Requests from your child',
    };
  }
  return {
    mode: 'self',
    tag: 'Self mode',
    you: 'partner',
    them: 'your friend',
    Them: 'Your friend',
    their: "your friend's",
    Their: "Your friend's",
    pairHint: 'Ask them to open block it., go to Partner, and tap "Show a pairing code".',
    displayHint: 'How you appear on their block card, e.g. your first name.',
    tokenHint: 'Share this only if you both agree block it. should come off. It works once.',
    resetHint: 'Their block it. password becomes this. Tell them, then they can change it.',
    requests: 'Unblock requests',
  };
}

export const STRICTNESS = [
  { value: 'relaxed', label: 'Relaxed', hint: 'Fewer false blocks.' },
  { value: 'standard', label: 'Standard', hint: 'The default.' },
  { value: 'strict', label: 'Strict', hint: 'Also blocks suggestive content.' },
];
