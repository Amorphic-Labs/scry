import { z } from "zod";

// scry-server's content policy refuses code made from strings. Zod would try that for each object
// schema, which the browser reports as a violation, so it interprets them: about 3 ms more for 1,000
// timeline steps. Imported before anything that builds a schema.
z.config({ jitless: true });
