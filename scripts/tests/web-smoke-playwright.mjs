// Shared by the ordinary board and spec workflows; run only via web-smoke.sh.
import { chromium } from 'playwright';

export async function openChromium({ chromeBinary, launch, requireThat, onLocalRequest = route => route.continue() }) {
  const browser = await chromium.launch({ executablePath: chromeBinary, timeout: 12000 });
  try {
    const context = await browser.newContext({ serviceWorkers: 'block' });
    let escaped = false, pageFault = false;
    context.on('weberror', () => { pageFault = true; });
    await context.route('**/*', route => {
      if (new URL(route.request().url()).origin !== launch.origin) {
        escaped = true;
        return route.abort();
      }
      return onLocalRequest(route);
    });
    return {
      async newPage({ routeHash = '', authenticate = true } = {}) {
        // No opener: each page has independent session storage in the same context.
        const page = await context.newPage();
        page.setDefaultTimeout(8000);
        await page.goto(`${launch.origin}/${routeHash}`);
        if (authenticate) {
          // Deliver the credential fragment locally, not as a navigation URL.
          await page.evaluate(hash => { location.hash = hash; }, launch.hash);
        }
        return page;
      },
      checkRequests() {
        requireThat(!escaped, 'Browser attempted a request outside the disposable origin');
        requireThat(!pageFault, 'Uncaught browser page error');
      },
      close: () => browser.close(),
    };
  } catch (error) {
    await browser.close();
    throw error;
  }
}
