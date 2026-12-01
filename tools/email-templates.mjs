// block it. auth email templates, styled like the site (design/theme.css):
// red #e10600, ink #0b0b0b, white, 900-weight headings, red pill button,
// 20px card with a 1.5px ink border. Email clients ignore <style> and web
// fonts in many places, so everything is inline and tables do the layout;
// LT Superior shows where the reader has it, else the system font.
//
//   node tools/email-templates.mjs            write supabase/templates/*.html + preview.html
//   node tools/email-templates.mjs --push     also set them on the hosted project
//                                             (needs SUPABASE_ACCESS_TOKEN; owner OK first)

import { writeFileSync, mkdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), '..');
const outDir = path.join(root, 'supabase', 'templates');
const site = JSON.parse(readFileSync(path.join(root, 'config', 'site.json'), 'utf8'));
const siteUrl = (site.site_url ?? 'https://blockit.cashroy.uk').replace(/\/$/, '');
const siteHost = new URL(siteUrl).host;

const RED = '#e10600', INK = '#0b0b0b', SOFT = '#5c5c5c', TINT = '#fff4f3';
const FONT = `'LT Superior', -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, Helvetica, Arial, sans-serif`;

// One email: heading, lines of text, then either a button (with the link
// spelled out underneath) or a code, then a "didn't ask?" note.
function layout({ preheader, heading, lines, button, code, note }) {
  const p = (t) => `<p style="margin:0 0 16px;font-size:17px;line-height:1.55;color:${INK};">${t}</p>`;
  const action = button
    ? `<table role="presentation" cellpadding="0" cellspacing="0" border="0" style="margin:8px 0 24px;"><tr><td style="border-radius:999px;background:${RED};">
<a href="${button.href}" style="display:inline-block;padding:16px 30px;font-family:${FONT};font-size:17px;font-weight:800;letter-spacing:-0.01em;color:#ffffff;text-decoration:none;border-radius:999px;">${button.label}</a>
</td></tr></table>
<p style="margin:0 0 6px;font-size:13px;line-height:1.5;color:${SOFT};">Button not working? Copy this link into your browser:</p>
<p style="margin:0 0 8px;font-size:13px;line-height:1.5;word-break:break-all;"><a href="${button.href}" style="color:${RED};">${button.href}</a></p>`
    : `<p style="margin:8px 0 24px;"><span style="display:inline-block;padding:14px 22px;border:1.5px solid ${INK};border-radius:14px;background:${TINT};font-size:30px;font-weight:900;letter-spacing:0.18em;color:${INK};">${code}</span></p>`;
  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light">
<meta name="supported-color-schemes" content="light">
<title>${heading}</title>
</head>
<body style="margin:0;padding:0;background:#ffffff;color:${INK};font-family:${FONT};-webkit-font-smoothing:antialiased;">
<div style="display:none;max-height:0;overflow:hidden;opacity:0;">${preheader}</div>
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" style="background:#ffffff;">
<tr><td align="center" style="padding:32px 16px;">
<table role="presentation" width="100%" cellpadding="0" cellspacing="0" border="0" style="max-width:520px;">
<tr><td style="padding:0 4px 20px;font-family:${FONT};font-size:26px;font-weight:900;letter-spacing:-0.03em;color:${INK};">block it<span style="color:${RED};">.</span></td></tr>
<tr><td style="border:1.5px solid ${INK};border-radius:20px;padding:30px 28px;font-family:${FONT};">
<div style="width:56px;height:6px;background:${RED};margin:0 0 20px;"></div>
<h1 style="margin:0 0 18px;font-family:${FONT};font-size:32px;line-height:1.05;font-weight:900;letter-spacing:-0.035em;color:${INK};">${heading}</h1>
${lines.map(p).join('\n')}
${action}
</td></tr>
<tr><td style="padding:18px 4px 0;font-family:${FONT};font-size:13px;line-height:1.55;color:${SOFT};">
${note}<br>
<strong style="color:${INK};">block it<span style="color:${RED};">.</span></strong> keeps your screen on your PC: it never sends screenshots or screen text anywhere. <a href="${siteUrl}" style="color:${SOFT};">${siteHost}</a>
</td></tr>
</table>
</td></tr>
</table>
</body>
</html>
`;
}

// Supabase Go-template variables: {{ .TokenHash }}, {{ .Token }}, {{ .NewEmail }}.
// Links go to our own site with the token hash (not {{ .ConfirmationURL }},
// which is a supabase.co address); the site checks it (api.takeEmailLink).
const link = (type) => `${siteUrl}/app/?token_hash={{ .TokenHash }}&amp;type=${type}`;
export const TEMPLATES = {
  confirmation: {
    subject: 'Confirm your email for block it.',
    html: layout({
      preheader: 'One tap to finish making your account.',
      heading: 'Confirm your email.',
      lines: ['Tap the button to finish making your <strong>block it.</strong> account.'],
      button: { label: 'Confirm my email', href: link('signup') },
      note: "Didn't sign up? Ignore this email and nothing happens.",
    }),
  },
  recovery: {
    subject: 'Reset your block it. password',
    html: layout({
      preheader: 'Choose a new password.',
      heading: 'Reset your password.',
      lines: ['Someone (hopefully you) asked to reset the password for this account.', 'Tap the button to choose a new one. The link works once and runs out after an hour.'],
      button: { label: 'Choose a new password', href: link('recovery') },
      note: "Didn't ask? Ignore this email: your password stays the same.",
    }),
  },
  magic_link: {
    subject: 'Your block it. sign-in link',
    html: layout({
      preheader: 'Tap to sign in.',
      heading: 'Sign in.',
      lines: ['Tap the button to sign in to <strong>block it.</strong> The link works once and runs out after an hour.'],
      button: { label: 'Sign me in', href: link('magiclink') },
      note: "Didn't ask? Ignore this email and nobody gets in.",
    }),
  },
  email_change: {
    subject: 'Confirm your new email for block it.',
    html: layout({
      preheader: 'Confirm the change of address.',
      heading: 'Confirm your new email.',
      lines: ['Tap the button to change your account email to <strong>{{ .NewEmail }}</strong>.'],
      button: { label: 'Confirm the change', href: link('email_change') },
      note: "Didn't ask? Ignore this email and your address stays the same.",
    }),
  },
  reauthentication: {
    subject: 'Your block it. code',
    html: layout({
      preheader: 'Your confirmation code.',
      heading: 'Your code.',
      lines: ['Enter this code to confirm it\'s you:'],
      code: '{{ .Token }}',
      note: "Didn't ask? Ignore this email. Someone may know your password, so think about changing it.",
    }),
  },
};

mkdirSync(outDir, { recursive: true });
for (const [name, t] of Object.entries(TEMPLATES)) writeFileSync(path.join(outDir, `${name}.html`), t.html);

// Preview with sample values, all templates on one page.
const sample = (h) => h.replaceAll('{{ .TokenHash }}', 'example').replaceAll('{{ .Token }}', '483920').replaceAll('{{ .NewEmail }}', 'new@example.com');
writeFileSync(path.join(outDir, 'preview.html'), `<!doctype html><meta charset="utf-8"><title>block it. emails</title>
<body style="margin:0;background:#eee;font-family:sans-serif">${Object.entries(TEMPLATES).map(([n, t]) =>
  `<p style="margin:24px auto 6px;max-width:600px;font-size:13px;color:#555">${n}: <b>${t.subject}</b></p><iframe style="display:block;margin:0 auto;width:600px;max-width:100%;height:560px;border:0;background:#fff" srcdoc="${sample(t.html).replaceAll('&', '&amp;').replaceAll('"', '&quot;')}"></iframe>`).join('\n')}</body>`);
console.log(`Wrote ${Object.keys(TEMPLATES).length} templates + preview.html to supabase/templates/`);

if (process.argv.includes('--push')) {
  const token = process.env.SUPABASE_ACCESS_TOKEN;
  if (!token) { console.error('SUPABASE_ACCESS_TOKEN not set'); process.exit(1); }
  const project = JSON.parse(readFileSync(path.join(root, 'supabase', 'project.json'), 'utf8'));
  const ref = project.ref ?? new URL(project.url).hostname.split('.')[0];
  const body = {};
  for (const [name, t] of Object.entries(TEMPLATES)) {
    body[`mailer_subjects_${name}`] = t.subject;
    body[`mailer_templates_${name}_content`] = t.html;
  }
  const r = await fetch(`https://api.supabase.com/v1/projects/${ref}/config/auth`, {
    method: 'PATCH', headers: { Authorization: `Bearer ${token}`, 'Content-Type': 'application/json' }, body: JSON.stringify(body),
  });
  if (!r.ok) { console.error(`Push failed: ${r.status} ${await r.text()}`); process.exit(1); }
  console.log(`Templates set on ${ref}.`);
}
