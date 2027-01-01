// Settings, About: "Invite a friend" and the README badge.
//
// Both are buttons the user goes looking for, never a prompt. Neither carries a
// code, a reward, a tracking parameter or any data from the install, and
// nothing on the page loads the badge image.
import { describe, expect, test } from 'bun:test';
import { APP_JS, cut, lift, read, t } from './lib/web.ts';

const src = read(APP_JS);
const block = cut(read('templates/settings.html'), 'id="share-cashpilotclub"', '</section>');
const URL_ = 'https://cashpilot.club/download/';

describe('the section', () => {
  test('the invite link is the plain download page', () => {
    expect(block).toContain(`<pre>${URL_}</pre>`);
    expect(src).toContain(`const INVITE_URL = '${URL_}';`);
    for (const [url] of (block + src).matchAll(/https:\/\/cashpilot\.club\/download[^\s<"')\]]*/g)) expect(url).not.toMatch(/[?#]/);
  });

  test('the badge is static and never loaded here', () => {
    const snippets = [...block.matchAll(/<pre>([\s\S]*?)<\/pre>/g)].map(m => m[1]);
    expect(snippets.slice(1)).toEqual([
      '[![Earning with CashPilot Club](https://img.shields.io/badge/earning%20with-CashPilot%20Club-fb7185)](https://cashpilot.club)',
      '&lt;a href="https://cashpilot.club"&gt;&lt;img alt="Earning with CashPilot Club" '
        + 'src="https://img.shields.io/badge/earning%20with-CashPilot%20Club-fb7185"&gt;&lt;/a&gt;',
    ]);
    // Escaped text, never a live <img>: the page must not fetch shields.io.
    expect(block).not.toContain('<img');
  });

  test('it is buttons, not a prompt', () => {
    expect(block).toContain('data-action="inviteFriend"');
    expect(block).not.toMatch(/dialog|modal/);
  });
});

describe('Invite a friend', () => {
  /** What the button does; `refusal` is the error the browser's share sheet ends with. */
  async function invite(navigator: any, refusal?: string) {
    const calls: [string, any][] = [];
    if (navigator.share) {
      navigator.share = async (data: object) => {
        calls.push(['share', data]);
        if (refusal) throw Object.assign(new Error('no'), { name: refusal });
      };
    }
    await lift(`${cut(src, '  const INVITE_URL', '  async function inviteFriend(')}
      ${cut(src, '  async function inviteFriend(', '\n  }\n')}\n  }`, ['inviteFriend'], {
      t, navigator, copyText: async (text: string) => { calls.push(['copy', text]); },
    }).inviteFriend();
    return calls;
  }

  test('opens the share sheet with the download page', async () => {
    const calls = await invite({ share: true });
    expect(calls).toEqual([['share', { url: URL_, title: 'CashPilot Club', text: expect.stringContaining('CashPilot Club') }]]);
  });

  test('without a share sheet it copies the link', async () => {
    expect(await invite({})).toEqual([['copy', URL_]]);
  });

  test('closing the share sheet does nothing more', async () => {
    expect((await invite({ share: true }, 'AbortError')).map(([what]) => what)).toEqual(['share']);
  });

  test('a refused share falls back to copying', async () => {
    expect((await invite({ share: true }, 'NotAllowedError')).map(([what]) => what)).toEqual(['share', 'copy']);
  });
});
