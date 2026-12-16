//! Hedgehog-style sequential and parallel (linearizable) state machine
//! verification against an abstract model (ADR 0008).

use std::borrow::Cow;
use std::sync::{Arc, Barrier};
use std::thread;

use crate::testing::prop::Gen;
use crate::testing::sandbox::splitmix64;

type CmdGenFn<S, C> = Arc<dyn Fn(&S) -> Option<Gen<C>> + Send + Sync>;
type CmdUpdateFn<S, C> = Arc<dyn Fn(&S, &C) -> S + Send + Sync>;
type CmdExecFn<R, C, O> = Arc<dyn Fn(&R, &C) -> Result<O, String> + Send + Sync>;
type CmdExpectedOutputFn<S, C, O> = Arc<dyn Fn(&S, &C) -> O + Send + Sync>;
type BranchPair<'a, S, C, R, O> = (
    Vec<BranchStep<'a, S, C, R, O>>,
    Vec<BranchStep<'a, S, C, R, O>>,
);

/// A state-machine command parameterized by abstract state `S` and real system `R`.
pub struct StateCommand<S, C, R, O> {
    pub name: Cow<'static, str>,
    pub require: Arc<dyn Fn(&S) -> bool + Send + Sync>,
    pub gen_cmd: CmdGenFn<S, C>,
    pub update: CmdUpdateFn<S, C>,
    pub execute: CmdExecFn<R, C, O>,
    pub expected_output: Option<CmdExpectedOutputFn<S, C, O>>,
}

impl<S, C, R, O> Clone for StateCommand<S, C, R, O> {
    fn clone(&self) -> Self {
        Self {
            name: self.name.clone(),
            require: Arc::clone(&self.require),
            gen_cmd: Arc::clone(&self.gen_cmd),
            update: Arc::clone(&self.update),
            execute: Arc::clone(&self.execute),
            expected_output: self.expected_output.as_ref().map(Arc::clone),
        }
    }
}

impl<S, C, R, O> StateCommand<S, C, R, O> {
    /// Creates a state-machine command specification without an explicit output oracle.
    #[must_use]
    pub fn new(
        name: impl Into<Cow<'static, str>>,
        require: impl Fn(&S) -> bool + Send + Sync + 'static,
        generator: Gen<C>,
        update: impl Fn(&S, &C) -> S + Send + Sync + 'static,
        execute: impl Fn(&R, &C) -> Result<O, String> + Send + Sync + 'static,
    ) -> Self
    where
        C: Clone + Send + Sync + 'static,
    {
        Self {
            name: name.into(),
            require: Arc::new(require),
            gen_cmd: Arc::new(move |_| Some(generator.clone())),
            update: Arc::new(update),
            execute: Arc::new(execute),
            expected_output: None,
        }
    }

    /// Creates a state-machine command specification whose model transition returns
    /// both the next state `S` and expected command output `O` (ADR 0014 I2).
    #[must_use]
    pub fn with_model(
        name: impl Into<Cow<'static, str>>,
        require: impl Fn(&S) -> bool + Send + Sync + 'static,
        generator: Gen<C>,
        model_step: impl Fn(&S, &C) -> (S, O) + Send + Sync + 'static,
        execute: impl Fn(&R, &C) -> Result<O, String> + Send + Sync + 'static,
    ) -> Self
    where
        S: 'static,
        C: Clone + Send + Sync + 'static,
        O: 'static,
    {
        let step = Arc::new(model_step);
        let step_state = Arc::clone(&step);
        Self {
            name: name.into(),
            require: Arc::new(require),
            gen_cmd: Arc::new(move |_| Some(generator.clone())),
            update: Arc::new(move |s, c| step_state(s, c).0),
            execute: Arc::new(execute),
            expected_output: Some(Arc::new(move |s, c| step(s, c).1)),
        }
    }

    /// Attaches an expected output predictor `(&S, &C) -> O` to this command.
    #[must_use]
    pub fn with_expected_output(
        mut self,
        expected_output: impl Fn(&S, &C) -> O + Send + Sync + 'static,
    ) -> Self {
        self.expected_output = Some(Arc::new(expected_output));
        self
    }
}

/// Runs `trials` sequential command traces against `init_model` and `make_real()`.
pub fn check_state_machine_sequential<S, C, R, O>(
    trials: usize,
    seed: u64,
    init_model: S,
    commands: &[StateCommand<S, C, R, O>],
    make_real: impl Fn() -> R,
) -> Result<(), String>
where
    S: Clone + Send + Sync + 'static,
    C: Clone + std::fmt::Debug + Send + Sync + 'static,
    O: PartialEq + std::fmt::Debug,
{
    for trial in 0..trials.max(1) {
        let mut s = init_model.clone();
        let real = make_real();
        let trace_seed = splitmix64(seed ^ (trial as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let steps = 4 + (splitmix64(trace_seed) % 12) as usize;
        let mut cur_seed = trace_seed;

        for step in 0..steps {
            cur_seed = splitmix64(cur_seed);
            let eligible: Vec<&StateCommand<S, C, R, O>> =
                commands.iter().filter(|c| (c.require)(&s)).collect();
            if eligible.is_empty() {
                break;
            }
            let cmd_spec = eligible[(cur_seed as usize) % eligible.len()];
            let Some(generator) = (cmd_spec.gen_cmd)(&s) else {
                continue;
            };
            let rose = generator.run((step * 100) / steps.max(1), splitmix64(cur_seed ^ 0x55));
            let cmd_val = rose.value;
            let expected_s = (cmd_spec.update)(&s, &cmd_val);
            match (cmd_spec.execute)(&real, &cmd_val) {
                Ok(actual_o) => {
                    if let Some(exp_fn) = &cmd_spec.expected_output {
                        let expected_o = exp_fn(&s, &cmd_val);
                        if actual_o != expected_o {
                            return Err(format!(
                                "sequential state machine output mismatch on trial {trial} step {step} (`{}` {:?}): expected {:?}, got {:?}",
                                cmd_spec.name, cmd_val, expected_o, actual_o
                            ));
                        }
                    }
                    s = expected_s;
                }
                Err(err) => {
                    return Err(format!(
                        "sequential state machine failed on trial {trial} step {step} (`{}` {:?}): {err}",
                        cmd_spec.name, cmd_val
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Runs `trials` parallel state-machine traces (prefix + 2 concurrent branches)
/// and checks linearizability against all valid interleavings of the model,
/// verifying both preconditions and command return values `O` (ADR 0014 I2).
pub fn check_state_machine_parallel<S, C, R, O>(
    trials: usize,
    seed: u64,
    init_model: S,
    commands: &[StateCommand<S, C, R, O>],
    make_real: impl Fn() -> R,
) -> Result<(), String>
where
    S: Clone + PartialEq + std::fmt::Debug + Send + Sync + 'static,
    C: Clone + std::fmt::Debug + Send + Sync + 'static,
    R: Sync,
    O: Clone + PartialEq + std::fmt::Debug + Send,
{
    for trial in 0..trials.max(1) {
        let mut s = init_model.clone();
        let real = make_real();
        let mut cur_seed = splitmix64(seed ^ (trial as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9));

        // 1. Execute sequential prefix
        for step in 0..3 {
            cur_seed = splitmix64(cur_seed);
            let eligible: Vec<&StateCommand<S, C, R, O>> =
                commands.iter().filter(|c| (c.require)(&s)).collect();
            if eligible.is_empty() {
                break;
            }
            let spec = eligible[(cur_seed as usize) % eligible.len()];
            let Some(generator) = (spec.gen_cmd)(&s) else {
                continue;
            };
            let cmd = generator.run(step * 20, splitmix64(cur_seed ^ 1)).value;
            let next_s = (spec.update)(&s, &cmd);
            let actual_o = (spec.execute)(&real, &cmd).map_err(|e| {
                format!("parallel state machine prefix failed on trial {trial}: {e}")
            })?;
            if let Some(exp_fn) = &spec.expected_output {
                let expected_o = exp_fn(&s, &cmd);
                if actual_o != expected_o {
                    return Err(format!(
                        "parallel state machine prefix output mismatch on trial {trial} step {step} (`{}` {:?}): expected {:?}, got {:?}",
                        spec.name, cmd, expected_o, actual_o
                    ));
                }
            }
            s = next_s;
        }

        // 2. Sample two branches from a valid interleaved schedule so at least one
        //    linearizable model trace exists, then execute concurrently via barrier.
        let (branch_a, branch_b) =
            sample_parallel_branches(&s, commands, splitmix64(cur_seed ^ 0x11), 3, 3);

        let barrier = Barrier::new(2);
        let (res_a, res_b) = thread::scope(|scope| {
            let h1 = scope.spawn(|| {
                barrier.wait();
                let mut outs = Vec::with_capacity(branch_a.len());
                for (spec, cmd) in &branch_a {
                    outs.push((spec.execute)(&real, cmd));
                }
                outs
            });
            let h2 = scope.spawn(|| {
                barrier.wait();
                let mut outs = Vec::with_capacity(branch_b.len());
                for (spec, cmd) in &branch_b {
                    outs.push((spec.execute)(&real, cmd));
                }
                outs
            });
            (h1.join().expect("branch A"), h2.join().expect("branch B"))
        });

        let outs_a: Vec<O> = res_a
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("parallel execution error on trial {trial}: {e}"))?;
        let outs_b: Vec<O> = res_b
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("parallel execution error on trial {trial}: {e}"))?;

        // Verify at least one interleaving of branch_a & branch_b exists whose
        // preconditions AND expected model outputs match the observed execution.
        if !has_valid_interleaving(&s, &branch_a, &outs_a, &branch_b, &outs_b) {
            let trace_a: Vec<String> = branch_a
                .iter()
                .zip(outs_a.iter())
                .map(|((spec, cmd), out)| format!("{}({cmd:?}) -> {out:?}", spec.name))
                .collect();
            let trace_b: Vec<String> = branch_b
                .iter()
                .zip(outs_b.iter())
                .map(|((spec, cmd), out)| format!("{}({cmd:?}) -> {out:?}", spec.name))
                .collect();
            return Err(format!(
                "no linearizable model interleaving matching observed outputs on parallel trial {trial} from state {s:?}: branch_a=[{}], branch_b=[{}]",
                trace_a.join(", "),
                trace_b.join(", ")
            ));
        }
    }
    Ok(())
}

type BranchStep<'a, S, C, R, O> = (&'a StateCommand<S, C, R, O>, C);

fn sample_parallel_branches<'a, S, C, R, O>(
    init: &S,
    commands: &'a [StateCommand<S, C, R, O>],
    mut seed: u64,
    len_a: usize,
    len_b: usize,
) -> BranchPair<'a, S, C, R, O>
where
    S: Clone,
    C: Clone + Send + Sync + 'static,
{
    let mut s = init.clone();
    let mut branch_a = Vec::with_capacity(len_a);
    let mut branch_b = Vec::with_capacity(len_b);
    for step in 0..(len_a + len_b) {
        seed = splitmix64(seed);
        let eligible: Vec<&StateCommand<S, C, R, O>> =
            commands.iter().filter(|c| (c.require)(&s)).collect();
        if eligible.is_empty() {
            break;
        }
        let spec = eligible[(seed as usize) % eligible.len()];
        let Some(generator) = (spec.gen_cmd)(&s) else {
            continue;
        };
        let cmd = generator.run(30 + step * 10, splitmix64(seed ^ 3)).value;
        s = (spec.update)(&s, &cmd);
        let put_a = if branch_a.len() >= len_a {
            false
        } else if branch_b.len() >= len_b {
            true
        } else {
            (splitmix64(seed ^ 7) & 1) == 0
        };
        if put_a {
            branch_a.push((spec, cmd));
        } else {
            branch_b.push((spec, cmd));
        }
    }
    (branch_a, branch_b)
}

fn has_valid_interleaving<S, C, R, O>(
    state: &S,
    a: &[BranchStep<'_, S, C, R, O>],
    outs_a: &[O],
    b: &[BranchStep<'_, S, C, R, O>],
    outs_b: &[O],
) -> bool
where
    O: PartialEq,
{
    if a.is_empty() && b.is_empty() {
        return true;
    }
    if let (Some(((spec, cmd), rest_a)), Some((actual_o, rest_outs_a))) =
        (a.split_first(), outs_a.split_first())
        && (spec.require)(state)
        && spec
            .expected_output
            .as_ref()
            .is_none_or(|exp| exp(state, cmd) == *actual_o)
    {
        let next_s = (spec.update)(state, cmd);
        if has_valid_interleaving(&next_s, rest_a, rest_outs_a, b, outs_b) {
            return true;
        }
    }
    if let (Some(((spec, cmd), rest_b)), Some((actual_o, rest_outs_b))) =
        (b.split_first(), outs_b.split_first())
        && (spec.require)(state)
        && spec
            .expected_output
            .as_ref()
            .is_none_or(|exp| exp(state, cmd) == *actual_o)
    {
        let next_s = (spec.update)(state, cmd);
        if has_valid_interleaving(&next_s, a, outs_a, rest_b, rest_outs_b) {
            return true;
        }
    }
    false
}
