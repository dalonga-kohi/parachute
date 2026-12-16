import { useEffect, useState } from "react";
import { ChevronLeft } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Slider } from "@/components/ui/slider";
import { Switch } from "@/components/ui/switch";
import type { AppState, Settings } from "@/lib/api";

interface Props {
  state: AppState;
  onBack: () => void;
  onSave: (s: Settings) => void;
  onModel: (slug: string) => void;
  onSignIn: () => void;
  onSignOut: () => void;
  onApiKey: (key: string | null) => void;
}

function Row({ label, children }: { label: string; children: React.ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-4 py-2.5">
      <span className="text-sm text-white/80">{label}</span>
      {children}
    </div>
  );
}

function Section({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <section className="flex flex-col">
      <h3 className="px-1 pb-1 text-[11px] font-medium uppercase tracking-[0.12em] text-white/35">{title}</h3>
      <div className="flex flex-col rounded-[22px] bg-white/5 px-4 py-1">{children}</div>
    </section>
  );
}

export function SettingsPanel({ state, onBack, onSave, onModel, onSignIn, onSignOut, onApiKey }: Props) {
  const s = state.settings;
  const set = <K extends keyof Settings>(k: K, v: Settings[K]) => onSave({ ...s, [k]: v });
  const [key, setKey] = useState("");
  // Track the slider locally and save once on release, not on every step.
  const [edge, setEdge] = useState(s.max_image_edge);
  useEffect(() => setEdge(s.max_image_edge), [s.max_image_edge]);

  return (
    <div className="flex h-full flex-col">
      <div className="flex items-center gap-2 px-3 pt-3 pb-2">
        <Button variant="ghost" size="icon-sm" onClick={onBack} aria-label="Back">
          <ChevronLeft strokeWidth={1.5} />
        </Button>
        <h2 className="text-[15px] font-medium">Settings</h2>
      </div>

      <div className="flex min-h-0 flex-1 flex-col gap-5 overflow-y-auto px-4 pb-5">
        <Section title="Account">
          {state.account ? (
            <>
              <Row label={state.account.email || "ChatGPT"}>
                <Button variant="ghost" size="sm" onClick={onSignOut}>
                  Sign out
                </Button>
              </Row>
              {!state.account.plan_usage && (
                <Row label="Plan usage is off">
                  <Button variant="glass" size="sm" onClick={onSignIn}>
                    Enable
                  </Button>
                </Row>
              )}
            </>
          ) : (
            <div className="py-3">
              <Button variant="primary" className="w-full" onClick={onSignIn}>
                Continue with ChatGPT
              </Button>
            </div>
          )}
        </Section>

        <Section title="Model">
          <div className="py-2.5">
            <Select value={state.model || undefined} onValueChange={onModel}>
              <SelectTrigger aria-label="Model">
                <SelectValue placeholder="Select a model" />
              </SelectTrigger>
              <SelectContent>
                {state.models.map((m) => (
                  <SelectItem key={m.slug} value={m.slug}>
                    {m.display_name || m.slug}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          <Row label="Reasoning">
            <Select value={s.reasoning_effort || "default"} onValueChange={(v) => set("reasoning_effort", v === "default" ? "" : v)}>
              <SelectTrigger className="h-8 w-32 rounded-full" aria-label="Reasoning effort">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {["default", "minimal", "low", "medium", "high"].map((v) => (
                  <SelectItem key={v} value={v}>
                    {v[0].toUpperCase() + v.slice(1)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </Row>
        </Section>

        <Section title="Display">
          <Row label="Minimal HUD">
            <Switch checked={s.minimal_hud} onCheckedChange={(v) => set("minimal_hud", v)} />
          </Row>
          <p className="pb-3 text-xs leading-5 text-muted-foreground">
            With the panel closed, show a blob with a one-line prompt instead of the side rail. It starts at the top
            centre and can be dragged anywhere. Click the blob for the full panel. Works best with Always listening.
          </p>
        </Section>

        <Section title="Voice">
          <p className="py-2 text-xs leading-5 text-muted-foreground">
            Live voice shares the mic and screen with OpenAI. To show it in the command panel,
            use API key mode and turn off local listening. API charges apply.
          </p>
          <Row label="Speak replies">
            <Switch checked={s.voice_replies} onCheckedChange={(v) => set("voice_replies", v)} />
          </Row>
          <Row label="Expressive speech">
            <Switch checked={s.expressive_voice} onCheckedChange={v => set("expressive_voice", v)} />
          </Row>
          <Row label="Continuous Live voice">
            <Switch checked={s.continuous_live} onCheckedChange={v => set("continuous_live", v)} />
          </Row>
          <p className="text-xs leading-5 text-muted-foreground">Keep sharing the mic and screen between Live requests for up to 10 minutes.</p>
          <Row label="Speech language">
            <Input className="w-28" placeholder="Auto" aria-label="Speech language"
              value={s.speech_language} onChange={(e) => set("speech_language", e.target.value)} />
          </Row>
          <p className="text-xs leading-5 text-muted-foreground">Whisper runs locally. Leave blank for automatic detection or enter a language code like en, es or pl for faster commands. Restart after changing.</p>
          <Row label="Always listening">
            <Switch checked={s.always_listening} onCheckedChange={(v) => set("always_listening", v)} />
          </Row>
          <Row label="Require “Hey Parachute”">
            <Switch checked={s.wake_word} onCheckedChange={v => set("wake_word", v)} />
          </Row>
          <p className="pb-3 text-xs leading-5 text-muted-foreground">With Always listening on, Parachute listens for the wake phrase. Follow-ups are accepted for 30 seconds. Say “go to sleep” to end early.</p>
        </Section>

        <Section title="Control">
          <Row label="Review before sending or deleting">
            <Switch checked={s.review_sensitive} onCheckedChange={(v) => set("review_sensitive", v)} />
          </Row>
          <Row label="Pause when I use the mouse or keyboard">
            <Switch checked={s.user_takeover} onCheckedChange={(v) => set("user_takeover", v)} />
          </Row>
          <Row label="Pointer tolerance">
            <Select value={s.pointer_tolerance || "standard"} onValueChange={(v) => set("pointer_tolerance", v as Settings["pointer_tolerance"])}>
              <SelectTrigger aria-label="Pointer tolerance" className="h-8 w-36 rounded-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="sensitive">Sensitive · 5 px</SelectItem>
                <SelectItem value="standard">Standard · 10 px</SelectItem>
                <SelectItem value="controller">Controller · ignores drift</SelectItem>
              </SelectContent>
            </Select>
          </Row>
          <Row label="Run simple commands instantly">
            <Switch checked={s.local_commands} onCheckedChange={(v) => set("local_commands", v)} />
          </Row>
          <p className="text-xs leading-5 text-muted-foreground">“Scroll down”, “open calculator”, “next tab” and similar commands run on this PC without the model.</p>
          <p className="text-xs leading-5 text-muted-foreground">Sending, paying or permanently deleting waits 3 seconds; press Esc to cancel. Press Esc twice to stop everything.</p>
          <Row label="Move my cursor">
            <Switch
              checked={s.cursor_mode === "follow"}
              onCheckedChange={(v) => set("cursor_mode", v ? "follow" : "restore")}
            />
          </Row>
          <div className="flex flex-col gap-3 py-3">
            <div className="flex items-center justify-between text-sm text-white/80">
              <span>Detail</span>
              <span className="text-xs text-white/40">{edge}px</span>
            </div>
            <Slider
              min={960}
              max={2048}
              step={32}
              value={[edge]}
              onValueChange={([v]) => setEdge(v)}
              onValueCommit={([v]) => { if (v !== s.max_image_edge) set("max_image_edge", v); }}
              aria-label="Screenshot size"
            />
          </div>
        </Section>

        <Section title="Shortcuts">
          {(
            [
              ["Show / hide", "hotkey_toggle_window"],
              ["Push to talk", "hotkey_push_to_talk"],
              ["Stop", "hotkey_stop"],
            ] as const
          ).map(([label, k]) => (
            <Row key={k} label={label}>
              <Input
                className="h-8 w-36 rounded-full text-center text-xs"
                defaultValue={s[k]}
                onBlur={(e) => e.target.value !== s[k] && set(k, e.target.value)}
                aria-label={label}
              />
            </Row>
          ))}
        </Section>

        <Section title="API key">
          <Row label="Use API key instead">
            <Switch
              checked={s.use_api_key}
              disabled={!state.has_api_key}
              onCheckedChange={(v) => set("use_api_key", v)}
            />
          </Row>
          <div className="flex gap-2 py-2.5">
            <Input
              type="password"
              placeholder={state.has_api_key ? "Saved" : "sk-…"}
              value={key}
              onChange={(e) => setKey(e.target.value)}
              aria-label="OpenAI API key"
            />
            {key ? (
              <Button
                variant="glass"
                size="sm"
                className="h-10"
                onClick={() => {
                  onApiKey(key.trim());
                  setKey("");
                }}
              >
                Save
              </Button>
            ) : (
              state.has_api_key && (
                <Button variant="ghost" size="sm" className="h-10" onClick={() => onApiKey(null)}>
                  Remove
                </Button>
              )
            )}
          </div>
        </Section>
      </div>
    </div>
  );
}
