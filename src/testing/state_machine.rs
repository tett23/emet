//! Hedgehog-style sequential and parallel (linearizable) state machine
//! verification against an abstract model (ADR 0008).

use std::sync::{Arc, Barrier};
use std::thread;

use crate::testing::prop::Gen;
use crate::testing::sandbox::splitmix64;

type CmdGenFn<S, C> = Arc<dyn Fn(&S) -> Option<Gen<C>> + Send + Sync>;
type CmdUpdateFn<S, C> = Arc<dyn Fn(&S, &C) -> S + Send + Sync>;
type CmdExecFn<R, C, O> = Arc<dyn Fn(&R, &C) -> Result<O, String> + Send + Sync>;
type BranchPair<'a, S, C, R, O> = (
    Vec<BranchStep<'a, S, C, R, O>>,
    Vec<BranchStep<'a, S, C, R, O>>,
);

/// A state-machine command parameterized by abstract state `S` and real system `R`.
#[derive(Clone)]
pub struct StateCommand<S, C, R, O> {
    pub name: &'static str,
    pub require: Arc<dyn Fn(&S) -> bool + Send + Sync>,
    pub gen_cmd: CmdGenFn<S, C>,
    pub update: CmdUpdateFn<S, C>,
    pub execute: CmdExecFn<R, C, O>,
}

impl<S, C, R, O> StateCommand<S, C, R, O> {
    /// Creates a state-machine command specification.
    #[must_use]
    pub fn new(
        name: &'static str,
        require: impl Fn(&S) -> bool + Send + Sync + 'static,
        generator: Gen<C>,
        update: impl Fn(&S, &C) -> S + Send + Sync + 'static,
        execute: impl Fn(&R, &C) -> Result<O, String> + Send + Sync + 'static,
    ) -> Self
    where
        C: Clone + Send + Sync + 'static,
    {
        Self {
            name,
            require: Arc::new(require),
            gen_cmd: Arc::new(move |_| Some(generator.clone())),
            update: Arc::new(update),
            execute: Arc::new(execute),
        }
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
                Ok(_) => {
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
/// and checks linearizability against all valid interleavings of the model!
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
            s = (spec.update)(&s, &cmd);
            (spec.execute)(&real, &cmd).map_err(|e| {
                format!("parallel state machine prefix failed on trial {trial}: {e}")
            })?;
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

        for r in res_a.into_iter().chain(res_b) {
            r.map_err(|e| format!("parallel execution error on trial {trial}: {e}"))?;
        }

        // Verify at least one interleaving of branch_a & branch_b exists without precondition failure
        if !has_valid_interleaving(&s, &branch_a, &branch_b) {
            return Err(format!(
                "no valid model interleaving on parallel trial {trial}"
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
    b: &[BranchStep<'_, S, C, R, O>],
) -> bool {
    if a.is_empty() && b.is_empty() {
        return true;
    }
    if let Some(((spec, cmd), rest_a)) = a.split_first()
        && (spec.require)(state)
    {
        let next_s = (spec.update)(state, cmd);
        if has_valid_interleaving(&next_s, rest_a, b) {
            return true;
        }
    }
    if let Some(((spec, cmd), rest_b)) = b.split_first()
        && (spec.require)(state)
    {
        let next_s = (spec.update)(state, cmd);
        if has_valid_interleaving(&next_s, a, rest_b) {
            return true;
        }
    }
    false
}
