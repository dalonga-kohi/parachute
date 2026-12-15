import * as React from "react";
import * as SwitchPrimitive from "@radix-ui/react-switch";
import { cn } from "@/lib/utils";

export const Switch = React.forwardRef<
  React.ComponentRef<typeof SwitchPrimitive.Root>,
  React.ComponentPropsWithoutRef<typeof SwitchPrimitive.Root>
>(({ className, ...props }, ref) => (
  <SwitchPrimitive.Root
    ref={ref}
    className={cn(
      "peer inline-flex h-6 w-10 shrink-0 cursor-pointer items-center rounded-full border border-white/10 bg-white/10 p-0.5 transition-colors focus-visible:ring-2 focus-visible:ring-ring data-[state=checked]:bg-white disabled:opacity-40",
      className,
    )}
    {...props}
  >
    <SwitchPrimitive.Thumb className="pointer-events-none block size-[18px] rounded-full bg-white shadow transition-transform data-[state=checked]:translate-x-4 data-[state=checked]:bg-black" />
  </SwitchPrimitive.Root>
));
Switch.displayName = "Switch";
