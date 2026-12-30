import { useSignIn } from "@scry/api/endpoints/sign-in/sign-in";
import type { SignInRequest } from "@scry/api/model";
import { useEffect, useId } from "react";
import type { FormEvent } from "react";
import { ScryLogo } from "#/components/shell/scry-logo";
import { Alert, AlertDescription } from "#/components/ui/alert";
import { Button } from "#/components/ui/button";
import { CodeBlock } from "#/components/ui/code-block";
import { FieldError } from "#/components/ui/field";
import { Input } from "#/components/ui/input";
import { Label } from "#/components/ui/label";
import { Spinner } from "#/components/ui/spinner";
import { TooltipProvider } from "#/components/ui/tooltip";
import { describeError } from "#/lib/problem";
import { linkCode } from "#/lib/sign-in";

/** Why a sign-in with a link's code or the key failed, in plain words. */
function failure(error: { status?: number }, refused: string): string {
  return error.status === 401 ? refused : describeError(error).message;
}

/**
 * The page a browser that isn't signed in sees in place of the app, at the address it asked for. A
 * link from `scry open` signs it in as the page opens; otherwise the reader runs `scry open` or
 * enters the key. Signed in, the page loads again.
 */
export function SignInPage() {
  const keyId = useId();
  const signIn = useSignIn({ mutation: { onSuccess: () => location.reload() } });
  const { mutate } = signIn;
  useEffect(() => {
    if (linkCode !== null) mutate({ data: { code: linkCode } });
  }, [mutate]);

  // The first render is before the effect sends the link's code.
  const sent: SignInRequest | null =
    signIn.variables?.data ?? (linkCode === null ? null : { code: linkCode });
  const isLink = sent !== null && "code" in sent;
  const isBusy = sent !== null && !signIn.isError;
  if (isLink && isBusy) {
    return (
      <main className="grid min-h-dvh place-items-center">
        <output className="flex items-center gap-2 text-sm text-muted-foreground">
          <Spinner aria-hidden="true" />
          Signing in…
        </output>
      </main>
    );
  }

  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const key = new FormData(event.currentTarget).get("key");
    if (typeof key === "string" && key.trim() !== "") mutate({ data: { key: key.trim() } });
  };
  const keyError =
    signIn.isError && !isLink ? failure(signIn.error, "This isn't scry's sign-in key.") : null;
  return (
    <TooltipProvider>
      <main className="grid min-h-dvh place-items-center p-5">
        <section className="flex w-full max-w-sm flex-col gap-3">
          <ScryLogo className="h-7 self-start" />
          <div className="border border-border bg-card">
            <div className="section-head">
              <h1 className="section-title">Sign in to scry</h1>
            </div>
            {signIn.isError && isLink && (
              <Alert variant="warning">
                <AlertDescription>
                  {failure(signIn.error, "This link has expired. Run the command for a new one.")}
                </AlertDescription>
              </Alert>
            )}
            <p className="px-5 py-3 text-xs text-pretty text-fg-1">
              On the computer that runs scry, run this command, then open one of the links it prints
              in this browser.
            </p>
            <CodeBlock code="scry open" />
            <form
              noValidate
              onSubmit={handleSubmit}
              className="flex flex-col gap-1 border-t border-line px-5 py-3"
            >
              <Label htmlFor={keyId}>Or enter the sign-in key</Label>
              <div className="flex items-center gap-1.5">
                <Input
                  id={keyId}
                  name="key"
                  type="password"
                  autoComplete="current-password"
                  aria-invalid={keyError !== null || undefined}
                  aria-describedby={keyError === null ? `${keyId}-hint` : `${keyId}-error`}
                />
                <Button type="submit" variant="primary" loading={isBusy}>
                  Sign in
                </Button>
              </div>
              {keyError === null ? (
                <p id={`${keyId}-hint`} className="text-xs text-muted-foreground">
                  <code>scry open --key</code> prints it.
                </p>
              ) : (
                <FieldError id={`${keyId}-error`}>{keyError}</FieldError>
              )}
            </form>
          </div>
        </section>
      </main>
    </TooltipProvider>
  );
}
